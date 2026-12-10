// Create kinetics and fluids: shafts, cogwheels, large cogwheels, power sources (creative motor, hand
// crank, water wheel, windmill bearing), consumers (mechanical drill, mechanical press, mechanical
// bearing) and stress. The two bearings carry the blocks stuck to their front as a turning contraption.
// Injected as `crate::game::create_kinetics`. Each kinetic block has a block entity holding
// its speed (rpm, signed). Speed spreads one block per tick from sources along a chain of
// "parents"; a block that loses its parent clears itself, so removing a source winds the
// network down without stale speeds circulating in loops. Every few ticks each source walks
// its whole network: if the consumers stress (impact x rpm) beats the sources capacity the
// sources stop until the load is cut.
use super::native_block_entity_draw::BlockEntityDraw;
use super::native_mobs::NativeSpawn;
use super::native_hooks::{NativeScreen, NativeScreenView};
use super::{Game, GameLevel};
use horizon_client::containers::{ModBlockEntity, ModContainer};
use horizon_client::hud::HudBatch;
use horizon_assets::item_model::DisplayContext;
use horizon_client::items::ItemStack;
use horizon_core::geometry::Direction;
use horizon_core::position::BlockPos;
use horizon_world::level::{LevelAccess, PlacementContext};
use horizon_world::nbt::{Compound, JavaString, Tag};
use horizon_world::registry::BlockStateId;
use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

pub const BE_ID: &str = "create:kinetic";
const NONE_HOPS: i32 = 255;
const MAX_HOPS: i32 = 128;
const MOTOR_DEFAULT_RPM: i32 = 16;
const MOTOR_MAX_RPM: i32 = 256;
const MOTOR_BLOCK: &str = "create:creative_motor";
const MOTOR_MENU: &str = "create:creative_motor";
const MOTOR_CAPACITY: i32 = 16384;
const CRANK_RPM: f32 = 32.0;
const CRANK_TICKS: i32 = 12;
const NET_LIMIT: usize = 2048;
const DEPOT_BLOCK: &str = "create:depot";
const DEPOT_BE: &str = "create:depot_be";
const HANDLE_RPM: f32 = 16.0;
// A flat item (a sheet, an ingot, a stick) lies down; an item with a solid model (a block) does not.
fn flat_item(game: &Game<'_>, stack: &ItemStack) -> bool {
    !game.resolve_item(stack, DisplayContext::Ground, None, 0).uses_block_light()
}

// Where the k-th of n stacks lies on a depot, from its middle.
fn depot_spot(n: usize, k: usize) -> [f32; 2] {
    match (n, k) {
        (1, _) => [0.0, 0.0],
        (2, 0) => [-0.22, 0.0],
        (2, _) => [0.22, 0.0],
        (3, 0) => [-0.22, -0.14],
        (3, 1) => [0.22, -0.14],
        (3, _) => [0.0, 0.22],
        (_, 0) => [-0.22, -0.22],
        (_, 1) => [0.22, -0.22],
        (_, 2) => [-0.22, 0.22],
        _ => [0.22, 0.22],
    }
}

// The light a part of a solid block is drawn with: the brightest of the cells around it, in the packing
// of BlockEntityDraw.light (16 times sky light in the low byte, 16 times block light in the next).
fn open_light(game: &Game<'_>, pos: [i32; 3]) -> u32 {
    let (mut block, mut sky) = (0u32, 0u32);
    for a in 0..3 {
        for sgn in [-1, 1] {
            let mut p = pos;
            p[a] += sgn;
            let (b, s) = game.native_light(p);
            block = block.max(u32::from(b));
            sky = sky.max(u32::from(s));
        }
    }
    (sky * 16) | ((block * 16) << 8)
}

// A small local particle (the window only).
fn puff(game: &mut Game<'_>, kind: horizon_client::particles::ParticleType, at: [f64; 3]) {
    use horizon_client::particles::ParticleOptions;
    if !game.native_window() {
        return;
    }
    game.particles.add_with(&ParticleOptions::simple(kind), at, [0.0, 0.05, 0.0], true, true);
}

const FUNNEL_BE: &str = "create:funnel_be";
const BASIN_BLOCK: &str = "create:basin";
const BASIN_BE: &str = "create:basin_be";
const BASIN_SLOTS: usize = 9;
// A mixing run is 100 units; each tick adds rpm / 16 units, between 1 and 5.
const MIX_UNITS: f32 = 100.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Shaft,
    Cogwheel,
    LargeCogwheel,
    Motor,
    Crank,
    Wheel,
    LargeWheel,
    Powered,
    Drill,
    Press,
    Mixer,
    Gearbox,
    Clutch,
    Gearshift,
    Chain,
    AdjChain,
    Belt,
    Pump,
    Valve,
    Handle,
    Millstone,
    Saw,
    Crusher,
    Crafter,
    Hose,
    Fan,
    Bearing,
    Windmill,
    Support,
    Psi,
    Deployer,
    Arm,
    Sequenced,
    Piston,
}

pub fn kind_of(block: &str) -> Option<Kind> {
    match block {
        "create:shaft" => Some(Kind::Shaft),
        "create:cogwheel" => Some(Kind::Cogwheel),
        "create:large_cogwheel" => Some(Kind::LargeCogwheel),
        "create:creative_motor" => Some(Kind::Motor),
        "create:hand_crank" => Some(Kind::Crank),
        "create:water_wheel" => Some(Kind::Wheel),
        "create:large_water_wheel" => Some(Kind::LargeWheel),
        "create:powered_shaft" => Some(Kind::Powered),
        "create:mechanical_drill" => Some(Kind::Drill),
        "create:mechanical_press" => Some(Kind::Press),
        "create:mechanical_mixer" => Some(Kind::Mixer),
        "create:gearbox" | "create:vertical_gearbox" => Some(Kind::Gearbox),
        "create:clutch" => Some(Kind::Clutch),
        "create:gearshift" => Some(Kind::Gearshift),
        "create:encased_chain_drive" => Some(Kind::Chain),
        "create:adjustable_chain_gearshift" => Some(Kind::AdjChain),
        "create:belt" => Some(Kind::Belt),
        "create:mechanical_pump" => Some(Kind::Pump),
        "create:fluid_valve" => Some(Kind::Valve),
        "create:copper_valve_handle" => Some(Kind::Handle),
        "create:millstone" => Some(Kind::Millstone),
        "create:mechanical_saw" => Some(Kind::Saw),
        "create:crushing_wheel" => Some(Kind::Crusher),
        "create:mechanical_crafter" => Some(Kind::Crafter),
        "create:hose_pulley" => Some(Kind::Hose),
        "create:encased_fan" => Some(Kind::Fan),
        "create:mechanical_bearing" => Some(Kind::Bearing),
        "create:windmill_bearing" => Some(Kind::Windmill),
        SUPPORT_BLOCK => Some(Kind::Support),
        PSI_BLOCK => Some(Kind::Psi),
        ARM_BLOCK => Some(Kind::Arm),
        "create:deployer" => Some(Kind::Deployer),
        "create:sequenced_gearshift" => Some(Kind::Sequenced),
        "create:mechanical_piston" | "create:sticky_mechanical_piston" => Some(Kind::Piston),
        _ => None,
    }
}

impl Kind {
    fn uses_facing(self) -> bool {
        matches!(self, Kind::Motor | Kind::Crank | Kind::Wheel | Kind::LargeWheel | Kind::Drill | Kind::Press | Kind::Belt | Kind::Pump | Kind::Handle | Kind::Hose | Kind::Saw | Kind::Crafter | Kind::Fan | Kind::Deployer | Kind::Piston | Kind::Bearing | Kind::Windmill | Kind::Psi)
    }
    fn is_source(self) -> bool {
        matches!(self, Kind::Motor | Kind::Crank | Kind::Wheel | Kind::LargeWheel | Kind::Powered | Kind::Handle | Kind::Windmill)
    }
    // Stress units per rpm a consumer asks for.
    fn impact(self) -> i32 {
        match self {
            Kind::Drill => 4,
            Kind::Press => 8,
            Kind::Pump => 4,
            Kind::Millstone => 4,
            Kind::Saw => 4,
            Kind::Crusher => 8,
            Kind::Crafter => 2,
            Kind::Mixer => 4,
            Kind::Hose => 4,
            Kind::Fan => 2,
            Kind::Bearing => 4,
            Kind::Deployer => 4,
            Kind::Arm => 2,
            Kind::Piston => 4,
            _ => 0,
        }
    }
    // Stress units a source gives while turning at `rpm`.
    fn capacity(self, rpm: f32) -> i32 {
        match self {
            Kind::Motor => MOTOR_CAPACITY,
            Kind::Crank | Kind::Handle => (8.0 * rpm.abs()) as i32,
            Kind::Wheel => (32.0 * rpm.abs()) as i32,
            Kind::LargeWheel => (128.0 * rpm.abs()) as i32,
            Kind::Windmill => (WINDMILL_STRESS_PER_RPM as f32 * rpm.abs()) as i32,
            _ => 0,
        }
    }
    fn label(self) -> &'static str {
        match self {
            Kind::Shaft => "Shaft",
            Kind::Cogwheel => "Cogwheel",
            Kind::LargeCogwheel => "Large Cogwheel",
            Kind::Motor => "Creative Motor",
            Kind::Crank => "Hand Crank",
            Kind::Wheel => "Water Wheel",
            Kind::LargeWheel => "Large Water Wheel",
            Kind::Powered => "Powered Shaft",
            Kind::Drill => "Mechanical Drill",
            Kind::Press => "Mechanical Press",
            Kind::Mixer => "Mechanical Mixer",
            Kind::Gearbox => "Gearbox",
            Kind::Clutch => "Clutch",
            Kind::Gearshift => "Gearshift",
            Kind::Chain => "Encased Chain Drive",
            Kind::AdjChain => "Adjustable Chain Gearshift",
            Kind::Belt => "Belt",
            Kind::Pump => "Mechanical Pump",
            Kind::Valve => "Fluid Valve",
            Kind::Handle => "Valve Handle",
            Kind::Millstone => "Millstone",
            Kind::Saw => "Mechanical Saw",
            Kind::Crusher => "Crushing Wheel",
            Kind::Crafter => "Mechanical Crafter",
            Kind::Hose => "Hose Pulley",
            Kind::Fan => "Encased Fan",
            Kind::Bearing => "Mechanical Bearing",
            Kind::Windmill => "Windmill Bearing",
            Kind::Support => "Support",
            Kind::Psi => "Portable Storage Interface",
            Kind::Deployer => "Deployer",
            Kind::Arm => "Mechanical Arm",
            Kind::Sequenced => "Sequenced Gearshift",
            Kind::Piston => "Mechanical Piston",
        }
    }
}

// A kinetic block as the network sees it. `axis` is 0/1/2 for x/y/z; a block with a
// `facing` has it in `front` (and its `axis` is that directions axis).
#[derive(Clone, Copy, Debug)]
pub struct Node {
    pub kind: Kind,
    pub axis: usize,
    pub front: [i32; 3],
    // Direction to the block feeding a gearbox (its source facing), zero if none.
    pub src: [i32; 3],
    // Chain drives: whether the chain runs along the first coordinate across the axis.
    pub first: bool,
    // Belts: whether this piece (a start, end or pulley) has a shaft across the belt.
    pub shaft: bool,
    // Clutches and gearshifts: whether a redstone signal reaches the block.
    pub powered: bool,
    // Belts: 0 flat, 1 rising towards the front, 2 falling towards the front, 3 vertical (front is then the side
    // the belt faces and the belt runs up).
    pub slope: u8,
    // Sequenced gearshifts: the speed modifier handed on now (0 idle, then 2, 1, -1 or -2).
    pub modi: f32,
}

impl Node {
    fn new(kind: Kind, axis: usize, front: [i32; 3]) -> Node {
        Node { kind, axis, front, src: [0; 3], first: false, shaft: false, powered: false, slope: 0, modi: 1.0 }
    }
    // The step from one piece of a belt to the next, from its start towards its end.
    fn along(&self) -> [i32; 3] {
        match self.slope {
            1 => [self.front[0], 1, self.front[2]],
            2 => [self.front[0], -1, self.front[2]],
            3 => [0, 1, 0],
            _ => self.front,
        }
    }
    fn is_chain(&self) -> bool {
        matches!(self.kind, Kind::Chain | Kind::AdjChain)
    }
    // The axis a chain drive links along (across its own axis).
    fn chain_axis(&self) -> usize {
        let mut across = (0..3).filter(|a| *a != self.axis);
        let low = across.next().unwrap_or(0);
        let high = across.next().unwrap_or(0);
        if self.first {
            low
        } else {
            high
        }
    }
    fn is_cog(&self) -> bool {
        matches!(
            self.kind,
            Kind::Cogwheel | Kind::LargeCogwheel | Kind::Pump | Kind::Crusher | Kind::Millstone | Kind::Crafter | Kind::Mixer
        )
    }
    // The axis the saw shaft runs along: across its facing, the lower axis when first is set.
    fn saw_axis(&self) -> usize {
        let f = axis_of(self.front);
        if self.front[1] == 0 {
            return f;
        }
        let mut across = (0..3).filter(|a| *a != f);
        let low = across.next().unwrap_or(0);
        let high = across.next().unwrap_or(0);
        if self.first {
            low
        } else {
            high
        }
    }
    // A small cog: the cogwheel, the mixer, pump, millstone and crafter, whose cogs mesh with their neighbours.
    fn small_cog(&self) -> bool {
        matches!(self.kind, Kind::Cogwheel | Kind::Mixer | Kind::Pump | Kind::Millstone | Kind::Crafter)
    }
    // The presss shaft runs across its facing.
    fn shaft_axis(&self) -> usize {
        if self.axis == 0 {
            2
        } else {
            0
        }
    }
    // Whether a shaft end of this block faces the neighbour in direction `d`.
    fn has_end(&self, d: [i32; 3]) -> bool {
        let unit = d.iter().filter(|c| **c != 0).count() == 1;
        match self.kind {
            Kind::Motor => d == self.front,
            Kind::Crank | Kind::Drill | Kind::Handle | Kind::Fan | Kind::Bearing | Kind::Windmill | Kind::Arm => d == neg(self.front),
            Kind::Gearbox => unit && d[self.axis] == 0,
            Kind::Pump => false,
            Kind::Crafter => false,
            Kind::Millstone => d == [0, -1, 0],
            Kind::Deployer | Kind::Piston => unit && d[self.chain_axis()] != 0,
            Kind::Saw => {
                if self.front[1] == 0 {
                    d == neg(self.front)
                } else {
                    unit && d[self.saw_axis()] != 0
                }
            }
            Kind::Hose => d == cw(self.front),
            Kind::Mixer => false,
            Kind::Clutch if self.powered => false,
            Kind::Belt => self.shaft && unit && d[self.shaft_axis()] != 0,
            _ => unit && d[self.axis] != 0,
        }
    }
}

// The mechanical pump is a small cogwheel turning on its facing axis (it has no shaft ends).

// Clockwise of a horizontal direction seen from above (north to east).
fn cw(d: [i32; 3]) -> [i32; 3] {
    [-d[2], 0, d[0]]
}

fn neg(d: [i32; 3]) -> [i32; 3] {
    [-d[0], -d[1], -d[2]]
}

fn parse_axis(s: &str) -> Option<usize> {
    match s {
        "x" => Some(0),
        "y" => Some(1),
        "z" => Some(2),
        _ => None,
    }
}

fn parse_dir(s: &str) -> Option<[i32; 3]> {
    match s {
        "down" => Some([0, -1, 0]),
        "up" => Some([0, 1, 0]),
        "north" => Some([0, 0, -1]),
        "south" => Some([0, 0, 1]),
        "west" => Some([-1, 0, 0]),
        "east" => Some([1, 0, 0]),
        _ => None,
    }
}

fn axis_of(d: [i32; 3]) -> usize {
    d.iter().position(|c| *c != 0).unwrap_or(1)
}

// Create's tunnel `axis` is the way the belt runs through it (its open ends are on that axis). The code below
// thinks in the side axis, across the belt, where the side outputs, the filters and the neighbours in a row are.
fn tunnel_side_axis(prop: &str) -> Option<usize> {
    parse_axis(prop).map(|m| if m == 0 { 2 } else { 0 })
}

fn tunnel_model_axis(side: usize) -> &'static str {
    axis_char(if side == 0 { 2 } else { 0 })
}

fn axis_char(axis: usize) -> &'static str {
    ["x", "y", "z"][axis.min(2)]
}

fn dir_name(d: [i32; 3]) -> &'static str {
    match d {
        [0, -1, 0] => "down",
        [0, 1, 0] => "up",
        [0, 0, -1] => "north",
        [0, 0, 1] => "south",
        [-1, 0, 0] => "west",
        _ => "east",
    }
}

// How a gearbox turns the output facing `dir` compared with its input facing `src`
// (Create: straight through reverses, a side output reverses when it shares the input sign).
fn gearbox_mod(src: [i32; 3], dir: [i32; 3]) -> f32 {
    if src == [0; 3] {
        return 1.0;
    }
    if axis_of(dir) == axis_of(src) {
        if dir == src {
            1.0
        } else {
            -1.0
        }
    } else if dir.iter().sum::<i32>() == src.iter().sum::<i32>() {
        -1.0
    } else {
        1.0
    }
}

// A powered gearshift turns what it hands on (away from its input) the other way.
fn shift_mod(node: &Node, dir: [i32; 3]) -> f32 {
    if node.kind == Kind::Sequenced && node.src != [0; 3] && dir != node.src {
        return node.modi;
    }
    if node.kind == Kind::Gearshift && node.powered && node.src != [0; 3] && dir != node.src {
        -1.0
    } else {
        1.0
    }
}

// The factor `f` with `my_speed = neighbour_speed * f` when `me` and the neighbour at
// offset `d` (neighbour minus me) are connected, else None. Rules as in Create:
//  - shaft ends facing each other: same speed;
//  - small cog and small cog: same axis, side by side in their plane: reversed;
//  - small cog and large cog: same axis, diagonal in their plane: 2:1, reversed;
//  - large cog and large cog: different axes, diagonal in the plane of both axes: reversed
//    or not by which side of each the neighbour is on.
pub fn link(me: &Node, d: [i32; 3], nb: &Node) -> Option<f32> {
    if me.has_end(d) && nb.has_end(neg(d)) {
        let f = if nb.kind == Kind::Gearbox {
            gearbox_mod(nb.src, neg(d))
        } else {
            shift_mod(nb, neg(d))
        };
        return Some(f);
    }
    // Chain to chain: each drive has one chain line, across its shaft. Two drives next to each other on
    // that line link whichever way their shafts run, as long as the line of each points at the other. A
    // shaft end never pairs with a chain side (it fails the checks above and here).
    if me.is_chain() && nb.is_chain() && d.iter().filter(|c| **c != 0).count() == 1 {
        let line = axis_of(d);
        if me.chain_axis() == line && nb.chain_axis() == line {
            return Some(1.0);
        }
    }
    if me.kind == Kind::Belt && nb.kind == Kind::Belt && me.front == nb.front && me.slope == nb.slope {
        let a = me.along();
        if d == a || d == [-a[0], -a[1], -a[2]] {
            return Some(1.0);
        }
    }
    if !me.is_cog() || !nb.is_cog() {
        return None;
    }
    let nonzero = d.iter().filter(|c| **c != 0).count();
    let (small_me, small_nb) = (me.small_cog(), nb.small_cog());
    if small_me && small_nb {
        return if me.axis == nb.axis && d[me.axis] == 0 && nonzero == 1 { Some(-1.0) } else { None };
    }
    if !small_me && !small_nb {
        if me.axis == nb.axis {
            return None;
        }
        let third = 3 - me.axis - nb.axis;
        if d[me.axis].abs() == 1 && d[nb.axis].abs() == 1 && d[third] == 0 {
            let mine = d[me.axis] > 0;
            let theirs = d[nb.axis] > 0;
            return Some(if mine ^ theirs { -1.0 } else { 1.0 });
        }
        return None;
    }
    // one small, one large
    if me.axis != nb.axis || d[me.axis] != 0 || nonzero != 2 {
        return None;
    }
    if small_me {
        Some(-2.0)
    } else {
        Some(-0.5)
    }
}

// Offsets worth looking at for `me`.
pub fn offsets(me: &Node) -> Vec<[i32; 3]> {
    let mut out = Vec::new();
    for a in 0..3 {
        for s in [-1, 1] {
            let mut d = [0; 3];
            d[a] = s;
            if me.has_end(d) {
                out.push(d);
            }
        }
    }
    if me.is_chain() {
        for sgn in [-1, 1] {
            let mut d = [0; 3];
            d[me.chain_axis()] = sgn;
            out.push(d);
        }
    }
    if me.kind == Kind::Belt {
        let a = me.along();
        out.push(a);
        out.push([-a[0], -a[1], -a[2]]);
    }
    if !me.is_cog() {
        return out;
    }
    let (p, q) = ((me.axis + 1) % 3, (me.axis + 2) % 3);
    if me.small_cog() {
        // small cogs side by side in the plane
        for a in [p, q] {
            for s in [-1, 1] {
                let mut d = [0; 3];
                d[a] = s;
                out.push(d);
            }
        }
    }
    // diagonal in the plane (small <-> large)
    for sp in [-1, 1] {
        for sq in [-1, 1] {
            let mut d = [0; 3];
            d[p] = sp;
            d[q] = sq;
            out.push(d);
        }
    }
    if !me.small_cog() {
        // diagonal in the plane of this axis and each other axis (large <-> large)
        for other in [p, q] {
            for sa in [-1, 1] {
                for so in [-1, 1] {
                    let mut d = [0; 3];
                    d[me.axis] = sa;
                    d[other] = so;
                    out.push(d);
                }
            }
        }
    }
    out
}

// ---- block entity data ----

fn get_f32(n: &Compound, k: &str) -> f32 {
    match n.get(&JavaString::from(k)) {
        Some(Tag::Float(bits)) => f32::from_bits(*bits),
        _ => 0.0,
    }
}

fn get_int(n: &Compound, k: &str, default: i32) -> i32 {
    match n.get(&JavaString::from(k)) {
        Some(Tag::Int(v)) => *v,
        _ => default,
    }
}

fn get_hops(n: &Compound) -> i32 {
    get_int(n, "hops", NONE_HOPS)
}

fn get_parent(n: &Compound) -> Option<[i32; 3]> {
    match n.get(&JavaString::from("parent")) {
        Some(Tag::IntArray(v)) if v.len() == 3 => Some([v[0], v[1], v[2]]),
        _ => None,
    }
}

fn put_int(n: &mut Compound, k: &str, v: i32) {
    n.insert(JavaString::from(k), Tag::Int(v));
}

fn put_f32(n: &mut Compound, k: &str, v: f32) {
    n.insert(JavaString::from(k), Tag::Float(v.to_bits()));
}

fn set_state(n: &mut Compound, speed: f32, hops: i32, parent: Option<[i32; 3]>) {
    put_f32(n, "speed", speed);
    put_int(n, "hops", hops);
    match parent {
        Some(p) => {
            n.insert(JavaString::from("parent"), Tag::IntArray(p.to_vec()));
        }
        None => {
            n.remove(&JavaString::from("parent"));
        }
    }
}

// ---- world access ----

fn slope_code(v: Option<&str>) -> u8 {
    match v {
        Some("upward") => 1,
        Some("downward") => 2,
        Some("vertical") => 3,
        _ => 0,
    }
}

fn node_at(game: &Game<'_>, p: [i32; 3]) -> Option<Node> {
    let kind = kind_of(&game.native_block(p))?;
    if kind == Kind::Mixer {
        // the mixer has no facing or axis property: its cog turns about the vertical axis
        return Some(Node::new(kind, 1, [0; 3]));
    }
    if kind == Kind::Millstone {
        return Some(Node::new(kind, 1, [0; 3]));
    }
    if kind == Kind::Arm {
        // the shaft is under the arm, over it on a ceiling
        let ceiling = game.native_block_property(p, "ceiling").map(|v| v.to_string()) == Some("true".to_string());
        return Some(Node::new(kind, 1, if ceiling { [0, -1, 0] } else { [0, 1, 0] }));
    }
    if kind == Kind::Hose {
        let front = parse_dir(&game.native_block_property(p, "facing")?)?;
        return Some(Node::new(kind, axis_of(cw(front)), front));
    }
    if kind == Kind::Valve {
        let front = parse_dir(&game.native_block_property(p, "facing")?)?;
        let first = game.native_block_property(p, "axis_along_first").map(|v| v == "true").unwrap_or(false);
        return Some(Node::new(kind, valve_axis(axis_of(front), first), front));
    }
    if kind.uses_facing() {
        let front = parse_dir(&game.native_block_property(p, "facing")?)?;
        let mut node = Node::new(kind, axis_of(front), front);
        if kind == Kind::Belt {
            node.shaft = game.native_block_property(p, "part").map(|v| v != "middle").unwrap_or(false);
            let sl = game.native_block_property(p, "slope").map(|v| v.to_string());
            node.slope = slope_code(sl.as_deref());
        }
        if matches!(kind, Kind::Saw | Kind::Deployer | Kind::Piston) {
            node.first = game.native_block_property(p, "axis_along_first").map(|v| v == "true").unwrap_or(false);
        }
        Some(node)
    } else {
        let mut axis = parse_axis(&game.native_block_property(p, "axis")?)?;
        if kind == Kind::Sequenced && game.native_block_property(p, "vertical").map(|v| v == "true").unwrap_or(false) {
            axis = 1;
        }
        let mut node = Node::new(kind, axis, [0; 3]);
        if node.is_chain() {
            node.first = game.native_block_property(p, "axis_along_first").map(|v| v == "true").unwrap_or(false);
        }
        if matches!(kind, Kind::Clutch | Kind::Gearshift) {
            node.powered = game.native_block_property(p, "powered").map(|v| v == "true").unwrap_or(false);
        }
        Some(node)
    }
}

#[derive(Clone, Copy)]
struct Reading {
    speed: f32,
    hops: i32,
    load: i32,
    cap: i32,
    target: f32,
    parent: Option<[i32; 3]>,
    modi: f32,
}

// What the kinetic block entity at `p` holds.
fn read_neighbour(game: &mut Game<'_>, p: [i32; 3]) -> Option<Reading> {
    game.native_with_mod_block_entity(p, |e| {
        if e.id == BE_ID {
            Some(Reading {
                speed: get_f32(&e.nbt, "speed"),
                hops: get_hops(&e.nbt),
                load: get_int(&e.nbt, "load", 0),
                cap: get_int(&e.nbt, "cap", 0),
                target: get_f32(&e.nbt, "target"),
                parent: get_parent(&e.nbt),
                modi: get_f32(&e.nbt, "sqm"),
            })
        } else {
            None
        }
    })
    .flatten()
}

struct Out {
    speed: f32,
    hops: i32,
    parent: Option<[i32; 3]>,
    load: i32,
    cap: i32,
}

fn idle() -> Out {
    Out { speed: 0.0, hops: NONE_HOPS, parent: None, load: 0, cap: 0 }
}

// Follows the parent links from the block at `pos` (whose parent is at offset `d`) up to a
// source that is turning. A broken link, a loop or a stopped source means the block should stop.
fn chain_ok(game: &mut Game<'_>, pos: [i32; 3], d: [i32; 3]) -> bool {
    let mut at = [pos[0] + d[0], pos[1] + d[1], pos[2] + d[2]];
    for _ in 0..=MAX_HOPS {
        let Some(r) = read_neighbour(game, at) else { return false };
        if r.speed == 0.0 {
            return false;
        }
        match r.parent {
            None => return r.hops == 0,
            Some(p) => at = [at[0] + p[0], at[1] + p[1], at[2] + p[2]],
        }
    }
    false
}

// One tick of a block that is not a source.
fn step(game: &mut Game<'_>, pos: [i32; 3], me: &Node, nbt: &Compound) -> Out {
    let speed = get_f32(nbt, "speed");
    let hops = get_hops(nbt);
    let at = |d: [i32; 3]| [pos[0] + d[0], pos[1] + d[1], pos[2] + d[2]];
    if let Some(d) = get_parent(nbt) {
        // Keep a parent that still feeds us from closer to a source; else wind down.
        let p = at(d);
        if let (Some(mut nb), Some(r)) = (node_at(game, p), read_neighbour(game, p)) {
            nb.src = r.parent.unwrap_or([0; 3]);
            nb.modi = r.modi;
            if let Some(f) = link(me, d, &nb) {
                let due = (game.ticks as i64 + i64::from(pos[0]) + i64::from(pos[1]) * 2 + i64::from(pos[2]) * 3).rem_euclid(3) == 0;
                if r.speed != 0.0 && r.hops < hops && r.hops + 1 <= MAX_HOPS && (!due || chain_ok(game, pos, d)) {
                    return Out { speed: r.speed * f, hops: r.hops + 1, parent: Some(d), load: r.load, cap: r.cap };
                }
            }
        }
        return idle();
    }
    if speed != 0.0 {
        return idle();
    }
    let mut best: Option<(i32, f32, [i32; 3], i32, i32)> = None;
    for d in offsets(me) {
        let p = at(d);
        let Some(mut nb) = node_at(game, p) else { continue };
        let Some(r) = read_neighbour(game, p) else { continue };
        nb.src = r.parent.unwrap_or([0; 3]);
            nb.modi = r.modi;
        let Some(f) = link(me, d, &nb) else { continue };
        if r.speed == 0.0 || r.hops >= MAX_HOPS {
            continue;
        }
        let cand = (r.hops + 1, r.speed * f, d, r.load, r.cap);
        let better = match best {
            None => true,
            Some(b) => cand.0 < b.0 || (cand.0 == b.0 && cand.1.abs() < b.1.abs()),
        };
        if better {
            best = Some(cand);
        }
    }
    match best {
        Some((h, s, d, load, cap)) => Out { speed: s, hops: h, parent: Some(d), load, cap },
        None => idle(),
    }
}

// ---- the depot: one stack lying on top, kept in the block entity ----

fn get_text(n: &Compound, k: &str) -> String {
    match n.get(&JavaString::from(k)) {
        Some(Tag::String(v)) => String::from_utf16_lossy(&v.0),
        _ => String::new(),
    }
}

const DEPOT_SLOTS: usize = 4;

// Adds as much of `count` as fits into stacks of at most 64 in a bag of at most `slots` stacks;
// returns how many went in.
fn stacks_add(bag: &mut Vec<(String, u32)>, item: &str, count: u32, slots: usize) -> u32 {
    let mut left = count;
    for entry in bag.iter_mut() {
        if entry.0 == item && entry.1 < 64 {
            let put = (64 - entry.1).min(left);
            entry.1 += put;
            left -= put;
        }
    }
    while left > 0 && bag.len() < slots {
        let put = left.min(64);
        bag.push((item.to_string(), put));
        left -= put;
    }
    count - left
}

// Everything on the depot: the first stack, then the others (results, by-products).
fn depot_list(n: &Compound) -> Vec<(String, u32)> {
    let mut v = Vec::new();
    let item = get_text(n, "item");
    let count = get_int(n, "count", 0);
    if !item.is_empty() && count > 0 {
        v.push((item, count as u32));
    }
    v.extend(bag_read(n, "ex"));
    v
}
fn depot_store(n: &mut Compound, list: &[(String, u32)]) {
    match list.first() {
        Some((item, count)) => {
            n.insert(JavaString::from("item"), Tag::String(JavaString::from(item.as_str())));
            put_int(n, "count", *count as i32);
        }
        None => {
            n.remove(&JavaString::from("item"));
            n.remove(&JavaString::from("count"));
        }
    }
    let rest: Vec<(String, u32)> = list.iter().skip(1).cloned().collect();
    bag_write(n, "ex", &rest);
}
fn depot_content(n: &Compound) -> Option<(String, u32)> {
    depot_list(n).into_iter().next()
}
fn depot_put(n: &mut Compound, content: Option<(String, u32)>) {
    let mut list = depot_list(n);
    match content {
        Some(c) => {
            if list.is_empty() {
                list.push(c);
            } else {
                list[0] = c;
            }
        }
        None => {
            if !list.is_empty() {
                list.remove(0);
            }
        }
    }
    depot_store(n, &list);
}
// Puts a whole stack on the depot when it fits; false leaves the depot as it was.
fn depot_push_all(game: &mut Game<'_>, p: [i32; 3], item: &str, count: u32) -> bool {
    let item = item.to_string();
    let ok = game
        .native_with_mod_block_entity(p, move |e| {
            let mut list = depot_list(&e.nbt);
            let mut trial = list.clone();
            if stacks_add(&mut trial, &item, count, DEPOT_SLOTS) != count {
                return false;
            }
            stacks_add(&mut list, &item, count, DEPOT_SLOTS);
            depot_store(&mut e.nbt, &list);
            true
        })
        .unwrap_or(false);
    if ok {
        game.native_block_entity_sync(p);
    }
    ok
}
fn depot_at(game: &mut Game<'_>, pos: [i32; 3]) -> Option<Option<(String, u32)>> {
    if game.native_block(pos) != DEPOT_BLOCK {
        return None;
    }
    game.native_with_mod_block_entity(pos, |e| depot_content(&e.nbt))
}

fn depot_set(game: &mut Game<'_>, pos: [i32; 3], content: Option<(String, u32)>) {
    let _ = game.native_with_mod_block_entity(pos, |e| depot_put(&mut e.nbt, content));
    game.native_block_entity_sync(pos);
}

// ---- the basin: item stacks kept in the block entity, put in and taken out by hand ----
// "in" holds what waits to be mixed, "out" what came out of the mixer, each as one text:
// item|count;item|count (up to nine stacks, 64 each).

fn bag_read(n: &Compound, key: &str) -> Vec<(String, u32)> {
    let text = get_text(n, key);
    let mut out = Vec::new();
    for part in text.split(';') {
        let mut f = part.splitn(2, '|');
        let (Some(item), Some(count)) = (f.next(), f.next()) else { continue };
        let Ok(count) = count.parse::<u32>() else { continue };
        if !item.is_empty() && count > 0 {
            out.push((item.to_string(), count));
        }
    }
    out
}

fn bag_write(n: &mut Compound, key: &str, bag: &[(String, u32)]) {
    let mut text = String::new();
    for (i, (item, count)) in bag.iter().enumerate() {
        if i > 0 {
            text.push(';');
        }
        text.push_str(item);
        text.push('|');
        text.push_str(&count.to_string());
    }
    n.insert(JavaString::from(key), Tag::String(JavaString::from(text.as_str())));
}

// Adds as much of `count` as fits (first into stacks of the same item, then into new stacks); returns
// how many went in.
fn bag_add(bag: &mut Vec<(String, u32)>, item: &str, count: u32) -> u32 {
    let mut left = count;
    for entry in bag.iter_mut() {
        if entry.0 == item && entry.1 < 64 {
            let put = (64 - entry.1).min(left);
            entry.1 += put;
            left -= put;
        }
    }
    while left > 0 && bag.len() < BASIN_SLOTS {
        let put = left.min(64);
        bag.push((item.to_string(), put));
        left -= put;
    }
    count - left
}

fn bag_total(bag: &[(String, u32)], item: &str) -> u32 {
    bag.iter().filter(|e| e.0 == item).map(|e| e.1).sum()
}

fn bag_take(bag: &mut Vec<(String, u32)>, item: &str, count: u32) {
    let mut left = count;
    for entry in bag.iter_mut() {
        if entry.0 == item && left > 0 {
            let t = entry.1.min(left);
            entry.1 -= t;
            left -= t;
        }
    }
    bag.retain(|e| e.1 > 0);
}

// A click on the basin: a held stack goes in (as much as fits); with an empty hand a stack comes out,
// the finished ones first.
fn basin_click(game: &mut Game<'_>, pos: [i32; 3]) {
    let got = game
        .native_with_mod_block_entity(pos, |e| {
            let mut out = bag_read(&e.nbt, "out");
            if !out.is_empty() {
                let first = out.remove(0);
                bag_write(&mut e.nbt, "out", &out);
                return Some(first);
            }
            let mut inb = bag_read(&e.nbt, "in");
            if !inb.is_empty() {
                let first = inb.remove(0);
                bag_write(&mut e.nbt, "in", &inb);
                return Some(first);
            }
            None
        })
        .flatten();
    if let Some((item, count)) = got {
        sfx(game, "minecraft:entity.item.frame.remove_item", pos, 0.6, 1.1);
        game.native_block_entity_sync(pos);
        let at = at_player(game, pos);
        game.spawn_item(stack_of(&item, count), at, [0.0, 0.0, 0.0], 0);
    }
}

// The basin is broken: everything in it drops.
fn basin_spill(game: &mut Game<'_>, pos: [i32; 3]) {
    let got = game.native_with_mod_block_entity(pos, |e| {
        let mut all = bag_read(&e.nbt, "in");
        all.extend(bag_read(&e.nbt, "out"));
        all
    });
    let at = [f64::from(pos[0]) + 0.5, f64::from(pos[1]) + 0.5, f64::from(pos[2]) + 0.5];
    for (item, count) in got.unwrap_or_default() {
        game.spawn_item(stack_of(&item, count), at, [0.0, 0.1, 0.0], 10);
    }
}

fn basin_mix_flag(game: &mut Game<'_>, basin: [i32; 3], on: bool) {
    let v = if on { 1 } else { 0 };
    let changed = game.native_with_mod_block_entity(basin, |e| {
        let same = get_int(&e.nbt, "mix", 0) == v;
        put_int(&mut e.nbt, "mix", v);
        !same
    });
    if changed == Some(true) {
        game.native_block_entity_sync(basin);
    }
}

fn basin_target_kind(game: &mut Game<'_>, p: [i32; 3]) -> bool {
    let name = game.native_block(p);
    name == DEPOT_BLOCK || name == "create:belt"
}

// Hands a stack to the depot or belt piece at `p` if it has room. True when it took it.
fn basin_give(game: &mut Game<'_>, p: [i32; 3], item: &str, count: u32) -> bool {
    let name = game.native_block(p);
    if name == DEPOT_BLOCK {
        return depot_push_all(game, p, item, count);
    }
    if name == "create:belt" {
        let item = item.to_string();
        let ok = game
            .native_with_mod_block_entity(p, move |e| {
                let mut v = belt_items(&e.nbt);
                let Some(spot) = belt_free_spot(&v) else { return false };
                v.push(BeltItem { item, count, p: spot, moving: false, pt: 0, pm: 0 });
                belt_store(&mut e.nbt, &v);
                true
            })
            .unwrap_or(false);
        if ok {
            game.native_block_entity_sync(p);
        }
        return ok;
    }
    false
}

// One tick of a basin: its outlet turns towards a belt or depot beside it (below first), and a finished
// stack goes out onto it when it has room. True when clients need a fresh picture.
fn basin_tick(game: &mut Game<'_>, pos: [i32; 3], nbt: &mut Compound) -> bool {
    let caught = basin_catch(game, pos, nbt);
    let rest = basin_tick_outlet(game, pos, nbt);
    caught || rest
}

// BasinBlock.updateEntityAfterFallOn: an item dropped on a basin lands in it and goes into its input.
fn basin_catch(game: &mut Game<'_>, pos: [i32; 3], nbt: &mut Compound) -> bool {
    if game.serving.is_none() && game.options.dedicated.is_none() {
        return false;
    }
    if (game.ticks as i64 + i64::from(pos[0]) + i64::from(pos[2])).rem_euclid(2) != 0 {
        return false;
    }
    let dim = game.dim.id().to_string();
    let (x, y, z) = (f64::from(pos[0]), f64::from(pos[1]), f64::from(pos[2]));
    // over the opening, resting on the rim or already inside it
    let found = game.native_item_entities(&dim, [x + 0.1, y + 0.3, z + 0.1], [x + 0.9, y + 1.7, z + 0.9]);
    let mut taken = false;
    for e in found {
        if e.stack.count == 0 || e.stack.extra.is_some() {
            continue;
        }
        let item = e.stack.item.to_string();
        let mut inb = bag_read(nbt, "in");
        let put = bag_add(&mut inb, &item, e.stack.count);
        if put == 0 {
            continue;
        }
        let mut rest = e.stack.clone();
        rest.count -= put;
        // the item is only put into the basin once it has really been taken off the ground (else it would be both)
        if game.native_set_item_entity(&dim, e.id, rest) {
            bag_write(nbt, "in", &inb);
            taken = true;
        }
    }
    if taken {
        sfx(game, "minecraft:entity.item.pickup", pos, 0.2, 1.4);
    }
    taken
}

fn basin_tick_outlet(game: &mut Game<'_>, pos: [i32; 3], nbt: &mut Compound) -> bool {
    if game.serving.is_none() && game.options.dedicated.is_none() {
        return false;
    }
    let n = get_int(nbt, "bt", 0) + 1;
    put_int(nbt, "bt", n % 100000);
    if n % 4 != 0 {
        return false;
    }
    let dirs: [(&str, [i32; 3]); 5] =
        [("down", [0, -1, 0]), ("east", [1, 0, 0]), ("north", [0, 0, -1]), ("south", [0, 0, 1]), ("west", [-1, 0, 0])];
    let current = game.native_block_property(pos, "facing").map(|v| v.to_string()).unwrap_or_default();
    // where each outlet would hand over: straight down, or across the rim at the basin level or one lower
    let spots = |d: [i32; 3]| -> Vec<[i32; 3]> {
        if d[1] != 0 {
            vec![[pos[0], pos[1] - 1, pos[2]]]
        } else {
            vec![[pos[0] + d[0], pos[1], pos[2] + d[2]], [pos[0] + d[0], pos[1] - 1, pos[2] + d[2]]]
        }
    };
    let mut wanted = current.clone();
    for (name, d) in dirs.iter() {
        if spots(*d).into_iter().any(|p| basin_target_kind(game, p)) {
            wanted = name.to_string();
            break;
        }
    }
    if wanted != current && !wanted.is_empty() {
        game.native_set_block_property(pos, "facing", &wanted);
    }
    let out = bag_read(nbt, "out");
    let Some((item, count)) = out.first().cloned() else { return false };
    let Some(d) = dirs.iter().find(|(name, _)| *name == wanted.as_str()).map(|(_, d)| *d) else { return false };
    for p in spots(d) {
        if basin_give(game, p, &item, count) {
            let mut rest = out.clone();
            rest.remove(0);
            bag_write(nbt, "out", &rest);
            return true;
        }
    }
    false
}

// ---- tunnels: a box over a belt piece. Items pass under it through two rows of flaps that swing as they go ----
// The tunnel axis runs across the belt; the flaps hang at both open ends, along the belt. Tunnels side by side
// across wide belts join up (t_left, t_right, cross).

const TUNNEL_BE: &str = "create:tunnel_be";

fn tunnel_name(name: &str) -> bool {
    name == "create:andesite_tunnel" || name == "create:brass_tunnel"
}

// The shape a tunnel takes from its neighbours along its axis.
// What stands in front of a tunnel end in direction `dir`: another tunnel (Some(false)), or a belt funnel on a belt that
// faces back at the tunnel, which Create calls extended (Some(true)); None if neither.
fn tunnel_end_cap(game: &Game<'_>, from: [i32; 3], dir: [i32; 3]) -> Option<bool> {
    let q = add3(from, dir);
    let name = game.native_block(q);
    if tunnel_name(&name) {
        return Some(false);
    }
    if funnel_brass(&name).is_some() {
        let on_belt = game.native_block_property(q, "on_belt").map(|v| v.to_string() == "true").unwrap_or(false);
        let facing = game.native_block_property(q, "facing").and_then(|v| parse_dir(&v.to_string()));
        // BeltFunnelBlock.getShapeForPosition: extended only when the belt under the funnel runs across the way
        // it faces (along the belt it is retracted)
        let belt_q = [q[0], q[1] - 1, q[2]];
        let across = game.native_block(belt_q) == "create:belt"
            && game.native_block_property(belt_q, "facing").and_then(|v| parse_dir(&v.to_string())).map(|b| axis_of(b) != axis_of(neg(dir))).unwrap_or(false);
        if on_belt && across && facing == Some(neg(dir)) {
            return Some(true);
        }
    }
    None
}

// The faces of a brass tunnel that have a filter box (BrassTunnelBlockEntity.isValidFaceForFilter: `sides.contains(side)`):
// both ends on the belt line always (where a flap hangs, unless another tunnel stands there) and the arms of a T or
// of the cross. Returns (key, normal): keys 0/1 are the low/high face across the belt, 2/3 the low/high end along it.
// `axis` is the side axis (across the belt).
fn tunnel_filter_faces(game: &Game<'_>, pos: [i32; 3], axis: usize) -> Vec<(usize, [i32; 3])> {
    let shape = game.native_block_property(pos, "shape").map(|v| v.to_string()).unwrap_or_default();
    let mut out = Vec::new();
    if shape == "closed" {
        return out;
    }
    let belt_axis = if axis == 0 { 2 } else { 0 };
    for (i, sign) in [-1i32, 1].into_iter().enumerate() {
        let mut end = [0i32; 3];
        end[belt_axis] = sign;
        if tunnel_end_cap(game, pos, end).is_none() {
            out.push((2 + i, end));
        }
    }
    if shape == "t_left" || shape == "t_right" || shape == "cross" {
        for (i, sign) in [-1i32, 1].into_iter().enumerate() {
            let mut side = [0i32; 3];
            side[axis] = sign;
            if tunnel_end_cap(game, pos, side).is_some() {
                continue;
            }
            // b6 of Create: the direction is positive, flipped when the axis is z
            let b6 = (sign > 0) ^ (axis == 2);
            if shape == "cross" || (shape == "t_left" && !b6) || (shape == "t_right" && b6) {
                out.push((i, side));
            }
        }
    }
    out
}

fn tunnel_shape(game: &mut Game<'_>, pos: [i32; 3], axis: usize) -> &'static str {
    // `axis` is the side axis (across the belt). With no belt (or depot) under it the tunnel is only its brass
    // plate; on one it takes Create's states.
    let below = [pos[0], pos[1] - 1, pos[2]];
    let carrier = game.native_block(below);
    if carrier != "create:belt" && carrier != DEPOT_BLOCK {
        return "closed";
    }
    let belt_axis = if axis == 0 { 2 } else { 0 };
    // Create: d is the positive way along the belt turned clockwise
    let d: [i32; 3] = if belt_axis == 0 { [0, 0, 1] } else { [-1, 0, 0] };
    // BeltTunnelBlock.hasValidOutput: a belt beside the belt that runs away from it, or something that takes items
    let valid = |game: &mut Game<'_>, side: [i32; 3]| -> bool {
        let q = add3(below, side);
        let b = game.native_block(q);
        if b == "create:belt" {
            node_at(game, q).map(|n| axis_of(n.front) == axis_of(side)).unwrap_or(false)
        } else {
            b == DEPOT_BLOCK
        }
    };
    let v1 = valid(game, d);
    let v2 = valid(game, neg(d));
    if v1 && v2 {
        return "cross";
    }
    if v1 {
        return "t_left";
    }
    if v2 {
        return "t_right";
    }
    // BeltTunnelBlock.canHaveWindow: a straight tunnel with a tunnel or an extended belt funnel on both of its belt
    // ends shows the window (but not with a funnel on both)
    let mut before = [0i32; 3];
    let mut after = [0i32; 3];
    before[belt_axis] = -1;
    after[belt_axis] = 1;
    match (tunnel_end_cap(game, pos, before), tunnel_end_cap(game, pos, after)) {
        (Some(a), Some(b)) if !(a && b) => "window",
        _ => "straight",
    }
}

// What a brass tunnel does with a stack that reached the middle of its belt piece.
enum Route {
    // the stack (what is left of it) goes on along the belt
    Pass(u32),
    // the stack waits in the middle with what is left of it
    Hold(u32),
    // the whole stack went off to the sides
    Gone,
}

const TUNNEL_MODES: [&str; 7] = ["Split", "Forced Split", "Round Robin", "Forced Round Robin", "Prefer Nearest", "Randomize", "Synchronize Inputs"];

// Tries to hand `count` of the item to the belt, depot or machine beside the tunnel on one side of its axis.
#[allow(dead_code)]
fn tunnel_give(game: &mut Game<'_>, below: [i32; 3], axis: usize, side: usize, item: &BeltItem, count: u32) -> bool {
    let mut dir = [0, 0, 0];
    dir[axis] = if side == 0 { -1 } else { 1 };
    let mut at = below;
    at[axis] += dir[axis];
    if is_air(&game.native_block(at)) {
        return false;
    }
    let out = Node::new(Kind::Belt, axis, dir);
    let part = BeltItem { count, ..item.clone() };
    belt_hand_over(game, below, &out, 1.0, &part, 0.0, 16.0)
}

// One place a tunnel group can send a stack: the belt, depot or machine beside the belt cell `from`, in direction `dir`.
struct TunnelDest {
    from: [i32; 3],
    dir: [i32; 3],
}

// The way the belt at `at` really carries its items in the world: its front, turned round when its rotation or its
// placement makes it run the other way (next to each other, belts are often driven opposite ways).
fn belt_move_dir(game: &mut Game<'_>, at: [i32; 3]) -> Option<[i32; 3]> {
    let n = node_at(game, at)?;
    if n.kind != Kind::Belt {
        return None;
    }
    let speed = game.native_with_mod_block_entity(at, |e| get_f32(&e.nbt, "speed")).unwrap_or(0.0);
    let sign = (if speed > 0.0 { 1.0f32 } else { -1.0 }) * belt_flip_of(&n);
    Some(if sign < 0.0 { neg(n.front) } else { n.front })
}

// Hands `count` of the item over from the belt cell `from` to what stands next to it in direction `dir`.
fn tunnel_give_dir(game: &mut Game<'_>, from: [i32; 3], dir: [i32; 3], item: &BeltItem, count: u32) -> bool {
    let at = add3(from, dir);
    if is_air(&game.native_block(at)) {
        return false;
    }
    // along the belt: its own front, and the sign of the way it runs; across it: a belt running that way
    let (out, sign) = match node_at(game, from) {
        Some(n) if n.kind == Kind::Belt && n.slope == 0 && axis_of(dir) == axis_of(n.front) => {
            let sg = if dir == n.front { 1.0f32 } else { -1.0 };
            (n, sg)
        }
        _ => (Node::new(Kind::Belt, axis_of(dir), dir), 1.0f32),
    };
    let part = BeltItem { count, ..item.clone() };
    let ok = belt_hand_over(game, from, &out, sign, &part, 0.0, 16.0);
    tunnel_marker(
        game,
        [f64::from(at[0]) + 0.5, f64::from(at[1]) + 1.2, f64::from(at[2]) + 0.5],
        if ok { "minecraft:redstone" } else { "minecraft:stick" },
        0,
    );
    if !ok {
        // say why, once in a while: what stands there and whether it is a belt running the same way
        let name = game.native_block(at).to_string();
        let belt = match node_at(game, at) {
            Some(n) if n.kind == Kind::Belt => {
                if n.front == dir { "a belt the same way".to_string() } else { "a belt facing another way".to_string() }
            }
            _ => "not a belt".to_string(),
        };
        let line = "Create tunnel: ".to_string()
            + &(at[0].to_string() + " " + &at[1].to_string() + " " + &at[2].to_string())
            + " took nothing ("
            + &name
            + ", "
            + &belt
            + ")";
        tunnel_note(game, &line);
    }
    ok
}

// What the game sees of the row of tunnels this one is in: one line for each tunnel and its belt.
fn tunnel_info(game: &mut Game<'_>, pos: [i32; 3]) {
    let Some(a) = game.native_block_property(pos, "axis") else { return };
    let Some(axis) = tunnel_side_axis(&a.to_string()) else {
        say(game, "Create tunnel: its axis is not understood");
        return;
    };
    let (lo, hi) = tunnel_group(game, pos, axis);
    let mode = game.native_with_mod_block_entity(pos, |e| get_int(&e.nbt, "mode", 0)).unwrap_or(0);
    let head = "Create tunnel: mode ".to_string() + &mode.to_string() + ", row " + &lo.to_string() + "+" + &hi.to_string();
    say(game, &head);
    for k in -lo..=hi {
        let mut p = pos;
        p[axis] += k;
        let belt = [p[0], p[1] - 1, p[2]];
        let tname = game.native_block(p).to_string();
        let bname = game.native_block(belt).to_string();
        let speed = game.native_with_mod_block_entity(belt, |e| get_f32(&e.nbt, "speed")).unwrap_or(-1.0);
        let front = match node_at(game, belt) {
            Some(n) => n.front[0].to_string() + " " + &n.front[1].to_string() + " " + &n.front[2].to_string(),
            None => "no belt".to_string(),
        };
        let beyond = game.native_block(add3(belt, node_at(game, belt).map(|n| n.front).unwrap_or([0, 0, 0]))).to_string();
        let line = "  ".to_string()
            + &k.to_string()
            + ": "
            + tname.trim_start_matches("create:")
            + ", belt "
            + bname.trim_start_matches("create:")
            + " speed "
            + &(speed as i32).to_string()
            + " facing "
            + &front
            + ", beyond: "
            + beyond.trim_start_matches("create:");
        say(game, &line);
        // also shown in the world, in case the chat is not seen: orange flames over every tunnel the game counts in
        // the row, blue flames on the belt beyond a tunnel when that belt can take what the tunnel sends it
        for i in 0..8 {
            let j = f64::from(i) * 0.09;
            game.native_flame_particle([f64::from(p[0]) + 0.2 + j, f64::from(p[1]) + 1.15, f64::from(p[2]) + 0.5], false);
        }
        if let Some(n) = node_at(game, belt) {
            if n.kind == Kind::Belt {
                let b2 = add3(belt, n.front);
                let takes = matches!(node_at(game, b2), Some(m) if m.kind == Kind::Belt && m.front == n.front);
                if takes {
                    for i in 0..8 {
                        let j = f64::from(i) * 0.09;
                        game.native_flame_particle([f64::from(b2[0]) + 0.2 + j, f64::from(b2[1]) + 0.95, f64::from(b2[2]) + 0.5], true);
                    }
                }
            }
        }
    }
}

// TEMPORARY diagnostic that cannot be missed: a marker item dropped in the world (picked up by nobody for a while).
// gold nugget over a tunnel that is routing a stack; redstone on the belt that took a stack, stick on the one that
// refused it. At most one every half second.
static TUNNEL_MARK: [std::sync::atomic::AtomicI64; 3] = [std::sync::atomic::AtomicI64::new(-1000), std::sync::atomic::AtomicI64::new(-1000), std::sync::atomic::AtomicI64::new(-1000)];

fn tunnel_marker(game: &mut Game<'_>, at: [f64; 3], item: &str, which: usize) {
    // the debug markers are switched off (they dropped items on the belts)
    const MARKERS: bool = false;
    if !MARKERS {
        return;
    }
    let now = game.ticks as i64;
    let last = TUNNEL_MARK[which].load(std::sync::atomic::Ordering::Relaxed);
    if now - last >= 10 || now < last {
        TUNNEL_MARK[which].store(now, std::sync::atomic::Ordering::Relaxed);
        game.spawn_item(stack_of(item, 1), at, [0.0, 0.0, 0.0], 6000);
    }
}

// paper: an output that a filter keeps this item out of (the hand-over is never tried)
fn tunnel_filtered(game: &mut Game<'_>, out: &TunnelOut, tunnel: [i32; 3]) {
    let at = match out.give {
        Some((f, d)) => add3(f, d),
        None => tunnel,
    };
    tunnel_marker(game, [f64::from(at[0]) + 0.5, f64::from(at[1]) + 1.6, f64::from(at[2]) + 0.5], "minecraft:paper", 2);
}

// At most one note from the tunnels every three seconds, so the chat is not flooded.
static TUNNEL_NOTE: std::sync::atomic::AtomicI64 = std::sync::atomic::AtomicI64::new(-1000);

fn tunnel_note(game: &mut Game<'_>, text: &str) {
    let now = game.ticks as i64;
    let last = TUNNEL_NOTE.load(std::sync::atomic::Ordering::Relaxed);
    if now - last >= 60 || now < last {
        TUNNEL_NOTE.store(now, std::sync::atomic::Ordering::Relaxed);
        say(game, text);
    }
}

// The turn each tunnel's round robin is on, kept in memory as well as in the tunnel (so it never depends on a write
// into the tunnel getting through while a belt is being ticked).
// The turn stays as long as the game runs (as Create's pointer does), so the lanes are served in one steady order
// however slowly or quickly stacks arrive. Changing the tunnel's mode (and back) starts the rotation again, on the
// lane the next stack comes in on.
static TUNNEL_TURN: Mutex<Option<HashMap<[i32; 3], (i32, i64)>>> = Mutex::new(None);

fn tunnel_turn_get(tunnel: [i32; 3], now: i64) -> Option<i32> {
    match TUNNEL_TURN.lock() {
        Ok(g) => g
            .as_ref()
            .and_then(|m| m.get(&tunnel).copied())
            .map(|(turn, last)| {
                let _ = (now, last);
                turn
            }),
        Err(_) => None,
    }
}

fn tunnel_turn_clear(tunnel: [i32; 3]) {
    if let Ok(mut g) = TUNNEL_TURN.lock() {
        if let Some(m) = g.as_mut() {
            m.remove(&tunnel);
        }
    }
    tunnel_wait_clear(tunnel);
}

fn tunnel_turn_set(tunnel: [i32; 3], turn: i32, now: i64) {
    if let Ok(mut g) = TUNNEL_TURN.lock() {
        g.get_or_insert_with(HashMap::new).insert(tunnel, (turn, now));
    }
}

// An output that is only busy for a moment (a belt whose entry still holds the last item) is waited for, up to two
// seconds, instead of passing the stack on to the next output at once: that is what made one lane get fewer and its
// neighbour more. Returns true while the wait goes on.
static TUNNEL_WAIT: Mutex<Option<HashMap<[i32; 3], i64>>> = Mutex::new(None);

fn tunnel_wait(tunnel: [i32; 3], now: i64) -> bool {
    let Ok(mut g) = TUNNEL_WAIT.lock() else { return false };
    let map = g.get_or_insert_with(HashMap::new);
    match map.get(&tunnel).copied() {
        None => {
            map.insert(tunnel, now);
            true
        }
        Some(start) if now >= start && now - start <= 40 => true,
        Some(_) => {
            map.remove(&tunnel);
            false
        }
    }
}

fn tunnel_wait_clear(tunnel: [i32; 3]) {
    if let Ok(mut g) = TUNNEL_WAIT.lock() {
        if let Some(m) = g.as_mut() {
            m.remove(&tunnel);
        }
    }
}

// One output of a tunnel group: `give` is the belt cell and direction the stack is handed over from (None is on
// along this tunnel's own belt), `allows` whether the filter of that side lets the item through.
struct TunnelOut {
    give: Option<([i32; 3], [i32; 3])>,
    allows: bool,
    // where it lies from left to right (seen standing at the ends of the belts, looking at the tunnels)
    lat: i32,
}

// Whether something that takes a stack stands next to the belt cell `from` in direction `dir`: a belt running that way,
// a saw, a depot or a basin. A solid block that cannot take it is no output (Create lists only real targets).
fn tunnel_can_take(game: &mut Game<'_>, from: [i32; 3], dir: [i32; 3]) -> bool {
    let next = add3(from, dir);
    // on along the belt the next piece has the same front as this one (it may run either way); to the side it has
    // to be a belt whose front is that side
    let along = matches!(node_at(game, from), Some(m) if m.kind == Kind::Belt && axis_of(m.front) == axis_of(dir));
    if let Some(n) = node_at(game, next) {
        if n.kind == Kind::Belt && (if along { axis_of(n.front) == axis_of(dir) && n.slope == 0 } else { n.front == dir }) {
            return true;
        }
        if n.kind == Kind::Saw {
            return true;
        }
    }
    if game.native_block(next) == BASIN_BLOCK {
        return true;
    }
    matches!(depot_at(game, next), Some(_))
}

// A brass tunnel decides where a stack goes, as BrassTunnelBlockEntity.distribute does. A row of connected tunnels is
// one distributor. Its outputs, in this order: the sides of this tunnel, on along its belt, then the other tunnels
// of the row (nearest first): their free sides at the ends of the row and on along their belts (never backwards).
// Modes (as in Create): 0 split, 1 forced split, 2 round robin, 3 forced round robin, 4 prefer nearest,
// 5 randomize, 6 synchronize.
fn tunnel_route(game: &mut Game<'_>, tunnel: [i32; 3], below: [i32; 3], item: &BeltItem, to_high: bool) -> Route {
    tunnel_marker(game, [f64::from(tunnel[0]) + 0.5, f64::from(tunnel[1]) + 1.6, f64::from(tunnel[2]) + 0.5], "minecraft:gold_nugget", 1);
    let Some(a) = game.native_block_property(tunnel, "axis") else { return Route::Pass(item.count) };
    let Some(axis) = tunnel_side_axis(&a.to_string()) else { return Route::Pass(item.count) };
    let (mode, rr_saved, f0, f1, e0, e1) = game
        .native_with_mod_block_entity(tunnel, |e| {
            (get_int(&e.nbt, "mode", 0), get_int(&e.nbt, "rr", 0), get_text(&e.nbt, "fl0"), get_text(&e.nbt, "fl1"), get_text(&e.nbt, "fl2"), get_text(&e.nbt, "fl3"))
        })
        .unwrap_or((0, 0, String::new(), String::new(), String::new(), String::new()));
    let _ = rr_saved;
    let lets = |f: &str| f.is_empty() || f == item.item;
    // the filter on the end the stack is heading for decides whether it may go on along the belt
    let end_filter = if to_high { e1 } else { e0 };
    let pass_ok = lets(&end_filter);
    let stay = |c: u32| if pass_ok { Route::Pass(c) } else { Route::Hold(c) };
    // Create's order of the four directions
    let order4: [[i32; 3]; 4] = [[0, 0, 1], [-1, 0, 0], [0, 0, -1], [1, 0, 0]];
    // the side that is to the left of someone who stands where the belts end and looks back at the tunnels
    let right: [i32; 3] = match belt_move_dir(game, below) {
        // from right to left, as someone at the ends of the belts sees the row
        Some(m) => [-m[2], 0, m[0]],
        None => [0, 0, 0],
    };
    let lat_of = |c: [i32; 3]| c[0] * right[0] + c[1] * right[1] + c[2] * right[2];
    let mut outs: Vec<TunnelOut> = Vec::new();
    // this tunnel: the sides across the belt, then on along the belt
    for dir in order4 {
        if dir[axis] == 0 {
            continue;
        }
        if tunnel_name(&game.native_block(add3(tunnel, dir))) || !tunnel_can_take(game, below, dir) {
            continue;
        }
        let side = if dir[axis] < 0 { 0 } else { 1 };
        outs.push(TunnelOut { give: Some((below, dir)), allows: lets(if side == 0 { &f0 } else { &f1 }), lat: lat_of(add3(below, dir)) });
    }
    outs.push(TunnelOut { give: None, allows: pass_ok, lat: lat_of(below) });
    // the rest of the row, each side of this tunnel in turn
    let (lo, hi) = tunnel_group(game, tunnel, axis);
    // BrassTunnelBlockEntity.getAdjacent: "left" is the counter-clockwise side of the tunnel's positive axis
    // direction: north when the row runs along z, east when it runs along x; the left chain comes first
    let left_is_low = axis == 2;
    let mut row: Vec<i32> = Vec::new();
    if left_is_low {
        row.extend((1..=lo).map(|d| -d));
        row.extend(1..=hi);
    } else {
        row.extend(1..=hi);
        row.extend((1..=lo).map(|d| -d));
    }
    // Synchronize Inputs: a stack waits until every tunnel of the row has one waiting, then all let go together
    if mode == 6 {
        let go = game
            .native_with_mod_block_entity(tunnel, |e| {
                let g = get_int(&e.nbt, "sy", 0) == 1;
                if g {
                    put_int(&mut e.nbt, "sy", 0);
                }
                g
            })
            .unwrap_or(false);
        if !go {
            let mut others: Vec<[i32; 3]> = Vec::new();
            let mut all_waiting = true;
            for &k in &row {
                let mut p = tunnel;
                p[axis] += k;
                let belt = [p[0], p[1] - 1, p[2]];
                if game.native_block(p) != "create:brass_tunnel" || game.native_block(belt) != "create:belt" {
                    continue;
                }
                let waiting = game
                    .native_with_mod_block_entity(belt, |e| belt_items(&e.nbt).iter().any(|b| !b.moving && (b.p - 0.5).abs() <= 0.35))
                    .unwrap_or(false);
                if waiting {
                    others.push(p);
                } else {
                    all_waiting = false;
                }
            }
            if !all_waiting {
                return Route::Hold(item.count);
            }
            for p in others {
                let _ = game.native_with_mod_block_entity(p, |e| put_int(&mut e.nbt, "sy", 1));
            }
        }
    }
    for k in row {
        let mut p = tunnel;
        p[axis] += k;
        let belt = [p[0], p[1] - 1, p[2]];
        let above = [f64::from(p[0]) + 0.5, f64::from(p[1]) + 1.6, f64::from(p[2]) + 0.5];
        if game.native_block(p) != "create:brass_tunnel" || game.native_block(belt) != "create:belt" {
            // apple: a tunnel of the row that is not a brass tunnel on a belt
            tunnel_marker(game, above, "minecraft:apple", 2);
            continue;
        }
        let Some(fwd) = belt_move_dir(game, belt) else {
            // bone: the belt under it is not understood as a belt piece
            tunnel_marker(game, above, "minecraft:bone", 2);
            continue;
        };
        let (g0, g1, g2, g3) = game
            .native_with_mod_block_entity(p, |e| (get_text(&e.nbt, "fl0"), get_text(&e.nbt, "fl1"), get_text(&e.nbt, "fl2"), get_text(&e.nbt, "fl3")))
            .unwrap_or_default();
        for dir in order4 {
            // never backwards along the belt
            if dir == neg(fwd) {
                continue;
            }
            if dir == fwd {
                let turning = game.native_with_mod_block_entity(belt, |e| get_f32(&e.nbt, "speed") != 0.0).unwrap_or(false);
                if !turning {
                    // coal: that belt does not turn
                    tunnel_marker(game, above, "minecraft:coal", 2);
                    continue;
                }
                let filter = if fwd[axis_of(fwd)] > 0 { &g3 } else { &g2 };
                outs.push(TunnelOut { give: Some((belt, dir)), allows: lets(filter), lat: lat_of(belt) });
            } else if dir[axis] != 0 {
                if tunnel_name(&game.native_block(add3(p, dir))) || !tunnel_can_take(game, belt, dir) {
                    continue;
                }
                let side = if dir[axis] < 0 { &g0 } else { &g1 };
                outs.push(TunnelOut { give: Some((belt, dir)), allows: lets(side), lat: lat_of(add3(belt, dir)) });
            }
        }
    }
    // Split and round robin go from left to right, starting with the lane the stack came in on
    if mode <= 3 && right != [0, 0, 0] {
        outs.sort_by_key(|o| o.lat);
    }
    let n = outs.len();
    let rr = match tunnel_turn_get(tunnel, game.ticks as i64) {
        Some(v) => v,
        None => outs.iter().position(|o| o.give.is_none()).unwrap_or(0) as i32,
    };
    let total = item.count;
    let force = mode == 1 || mode == 3;
    let split = mode == 0 || mode == 1;
    let mut first = rr.rem_euclid(n as i32) as usize;
    if mode == 5 {
        first = ((fan_rand() * n as f32) as usize).min(n - 1);
    } else if mode == 4 || mode == 6 {
        first = 0;
    }
    let order: Vec<usize> = (0..n).map(|k| (first + k) % n).collect();
    let mut moved = 0u32; // handed to other belts, depots, machines
    let mut kept = 0u32; // goes on along this tunnel's belt
    let mut left = total; // nobody took it
    let mut failed = false;
    // the output that took the stack: the next one in turn is the one after it, so an output that refuses does not
    // give its neighbour a double turn
    let mut accepted: Option<usize> = None;
    if split {
        // every output its share (the first ones one more when it does not divide); what an output cannot take
        // goes round once more among the others
        let mut active = order.clone();
        for _ in 0..2 {
            if left == 0 || active.is_empty() {
                break;
            }
            let t = active.len() as u32;
            let share = left / t;
            let mut rest = left % t;
            let mut next: Vec<usize> = Vec::new();
            let mut round = left;
            for &i in &active {
                let amount = share + if rest > 0 { rest -= 1; 1 } else { 0 };
                if amount == 0 {
                    next.push(i);
                    continue;
                }
                if !outs[i].allows {
                    tunnel_filtered(game, &outs[i], tunnel);
                }
                let ok = outs[i].allows
                    && match outs[i].give {
                        None => {
                            kept += amount;
                            true
                        }
                        Some((f, d)) => {
                            let done = tunnel_give_dir(game, f, d, item, amount);
                            if done {
                                moved += amount;
                            }
                            done
                        }
                    };
                if ok {
                    round -= amount;
                    next.push(i);
                    if accepted.is_none() {
                        accepted = Some(i);
                    }
                } else {
                    if total == 1 && accepted.is_none() && outs[i].allows {
                        if let Some((f, d)) = outs[i].give {
                            if tunnel_can_take(game, f, d) && tunnel_wait(tunnel, game.ticks as i64) {
                                return Route::Hold(total);
                            }
                        }
                    }
                    failed = true;
                }
            }
            left = round;
            active = next;
            if force {
                break;
            }
        }
    } else {
        // the whole stack to the first output that takes it (forced: only to the one whose turn it is)
        let tries = if force { 1 } else { n };
        for &i in order.iter().take(tries) {
            if left == 0 {
                break;
            }
            if !outs[i].allows {
                tunnel_filtered(game, &outs[i], tunnel);
                failed = true;
                continue;
            }
            match outs[i].give {
                None => {
                    kept += left;
                    left = 0;
                    accepted = Some(i);
                }
                Some((f, d)) => {
                    if tunnel_give_dir(game, f, d, item, left) {
                        moved += left;
                        left = 0;
                        accepted = Some(i);
                    } else {
                        // the output whose turn it is, only busy: wait for it a little
                        if accepted.is_none() && i == order[0] && tunnel_can_take(game, f, d) && tunnel_wait(tunnel, game.ticks as i64) {
                            return Route::Hold(left);
                        }
                        failed = true;
                    }
                }
            }
        }
    }
    if moved > 0 || kept > 0 {
        tunnel_wait_clear(tunnel);
        let next = match accepted {
            Some(i) => i as i32 + 1,
            None => rr + 1,
        };
        tunnel_turn_set(tunnel, next.rem_euclid(1000), game.ticks as i64);
        let _ = game.native_with_mod_block_entity(tunnel, move |e| put_int(&mut e.nbt, "rr", next.rem_euclid(1000)));
    }
    let remaining = kept + left;
    {
        let line = "Create tunnel: mode ".to_string()
            + &mode.to_string()
            + ", row "
            + &lo.to_string()
            + "+"
            + &hi.to_string()
            + ", "
            + &n.to_string()
            + " outputs, stack "
            + &total.to_string()
            + ", started at "
            + &first.to_string()
            + ", handed on "
            + &moved.to_string()
            + ", kept "
            + &kept.to_string()
            + ", refused "
            + &left.to_string();
        tunnel_note(game, &line);
    }
    if remaining == 0 {
        return Route::Gone;
    }
    if force && failed {
        return Route::Hold(remaining);
    }
    if left > 0 {
        // nobody took it
        return if force { Route::Hold(remaining) } else { stay(remaining) };
    }
    Route::Pass(remaining)
}

// Steps a brass tunnel to the next (or the previous) distribution mode and says which one it is.
#[allow(dead_code)]
fn tunnel_step_mode(game: &mut Game<'_>, pos: [i32; 3], by: i32) {
    let next = game
        .native_with_mod_block_entity(pos, move |e| {
            let next = (get_int(&e.nbt, "mode", 0) + by).rem_euclid(7);
            put_int(&mut e.nbt, "mode", next);
            let mv = get_int(&e.nbt, "mv", 0) + 1;
            put_int(&mut e.nbt, "mv", mv);
            next
        })
        .unwrap_or(0);
    game.native_block_entity_sync(pos);
    sfx(game, "minecraft:block.iron_trapdoor.open", pos, 0.4, 1.4);
    say(game, &format!("Brass tunnel: {}", TUNNEL_MODES[next as usize]));
}

// A click on a tunnel: the wrench steps a brass tunnel through its modes; an item on a side face sets the
// filter of that side, a crouching empty hand takes it off.
fn tunnel_click(game: &mut Game<'_>, pos: [i32; 3], held: Option<&str>, clear: bool) {
    if game.native_block(pos) != "create:brass_tunnel" {
        return;
    }
    if held == Some("create:wrench") {
        // the mode is a value box on top of the tunnel: the wrench changes it only when aimed at that box, not
        // from the sides or anywhere else on the block
        if !filter_slot_aimed(game, pos, "create:brass_tunnel").map_or(false, |s| s.top) {
            return;
        }
        let newest = tunnel_row_newest(game, pos);
        tunnel_row_reset(game, pos);
        let next = game
            .native_with_mod_block_entity(pos, move |e| {
                let next = (get_int(&e.nbt, "mode", 0) + 1) % 7;
                put_int(&mut e.nbt, "mode", next);
                put_int(&mut e.nbt, "mv", newest + 1);
                next
            })
            .unwrap_or(0);
        sfx(game, "minecraft:block.iron_trapdoor.open", pos, 0.4, 1.4);
        say(game, &format!("Brass tunnel: {}", TUNNEL_MODES[next as usize]));
        return;
    }
    let Some(slot) = filter_slot_aimed(game, pos, "create:brass_tunnel") else { return };
    if slot.top {
        return;
    }
    let side = slot.key as usize;
    let key = format!("fl{}", side);
    let item = if clear { String::new() } else { held.unwrap_or("").to_string() };
    let had = game
        .native_with_mod_block_entity(pos, move |e| {
            let had = !get_text(&e.nbt, &key).is_empty();
            e.nbt.insert(JavaString::from(key.as_str()), Tag::String(JavaString::from(item.as_str())));
            had
        })
        .unwrap_or(false);
    sfx(game, "minecraft:block.iron_trapdoor.close", pos, 0.4, 1.6);
    let newest = tunnel_row_newest(game, pos);
    let _ = game.native_with_mod_block_entity(pos, move |e| put_int(&mut e.nbt, "mv", newest + 1));
    game.native_block_entity_sync(pos);
    say(game, &(if clear { if had { "Brass tunnel: filter removed" } else { "Brass tunnel: no filter set" } } else { "Brass tunnel: filter set" }).to_string());
}

// Starts the rotation of every tunnel in the row over.
fn tunnel_row_reset(game: &mut Game<'_>, pos: [i32; 3]) {
    let Some(a) = game.native_block_property(pos, "axis") else { return };
    let Some(axis) = tunnel_side_axis(&a.to_string()) else { return };
    let (lo, hi) = tunnel_group(game, pos, axis);
    for k in -lo..=hi {
        let mut p = pos;
        p[axis] += k;
        tunnel_turn_clear(p);
    }
}

// The newest setting version held anywhere in the row of tunnels this one stands in.
fn tunnel_row_newest(game: &mut Game<'_>, pos: [i32; 3]) -> i32 {
    let Some(a) = game.native_block_property(pos, "axis") else { return 0 };
    let Some(axis) = tunnel_side_axis(&a.to_string()) else { return 0 };
    let (lo, hi) = tunnel_group(game, pos, axis);
    let mut newest = 0;
    for k in -lo..=hi {
        let mut p = pos;
        p[axis] += k;
        if let Some(v) = game.native_with_mod_block_entity(p, |e| get_int(&e.nbt, "mv", 0)) {
            newest = newest.max(v);
        }
    }
    newest
}

// How many tunnels of the same axis stand in a row on the low and on the high side of this one.
fn tunnel_group(game: &mut Game<'_>, pos: [i32; 3], axis: usize) -> (i32, i32) {
    let want = tunnel_model_axis(axis);
    let linked = |game: &mut Game<'_>, p: [i32; 3]| -> bool {
        tunnel_name(&game.native_block(p))
            && game.native_block_property(p, "axis").map(|v| v.to_string() == want).unwrap_or(false)
    };
    let mut lo = 0;
    while lo < 16 {
        let mut p = pos;
        p[axis] -= lo + 1;
        if !linked(game, p) {
            break;
        }
        lo += 1;
    }
    let mut hi = 0;
    while hi < 16 {
        let mut p = pos;
        p[axis] += hi + 1;
        if !linked(game, p) {
            break;
        }
        hi += 1;
    }
    (lo, hi)
}

// One tick of a tunnel on the server: keep its shape in step with its neighbours. A row of brass tunnels has one
// settings box, one on every tunnel, and one mode shared by the whole row.
fn tunnel_tick(game: &mut Game<'_>, pos: [i32; 3], nbt: &mut Compound) {
    if game.serving.is_none() && game.options.dedicated.is_none() {
        return;
    }
    let Some(a) = game.native_block_property(pos, "axis") else { return };
    let Some(mut axis) = tunnel_side_axis(&a.to_string()) else { return };
    // as in Create a tunnel's axis is the belt's: its open ends are on the belt line, its sides across it
    let under = [pos[0], pos[1] - 1, pos[2]];
    if game.native_block(under) == "create:belt" {
        if let Some(n) = node_at(game, under) {
            let belt_axis = axis_of(n.front);
            let across = if belt_axis == 0 { 2 } else { 0 };
            if across != axis {
                game.native_set_block_property(pos, "axis", axis_char(belt_axis));
                axis = across;
            }
        }
    }
    let want = tunnel_shape(game, pos, axis);
    let now = game.native_block_property(pos, "shape").map(|v| v.to_string()).unwrap_or_default();
    if now != want {
        game.native_set_block_property(pos, "shape", want);
    }
    if game.native_block(pos) != "create:brass_tunnel" {
        return;
    }
    let mut changed = false;
    let (lo, hi) = tunnel_group(game, pos, axis);
    // TEMPORARY diagnostic: every second an orange flame over a tunnel that counts four more tunnels in its row, a
    // blue flame on the belt past it when that belt can take what the tunnel hands on
    if (game.ticks as i64 + i64::from(pos[0]) + i64::from(pos[2])).rem_euclid(20) == 0 {
        if lo + hi >= 4 {
            for i in 0..6 {
                game.native_flame_particle([f64::from(pos[0]) + 0.2 + f64::from(i) * 0.12, f64::from(pos[1]) + 1.2, f64::from(pos[2]) + 0.5], false);
            }
        }
        let belt = [pos[0], pos[1] - 1, pos[2]];
        if let Some(n) = node_at(game, belt) {
            if n.kind == Kind::Belt {
                let b2 = add3(belt, n.front);
                if matches!(node_at(game, b2), Some(m) if m.kind == Kind::Belt && m.front == n.front) {
                    for i in 0..6 {
                        game.native_flame_particle([f64::from(b2[0]) + 0.2 + f64::from(i) * 0.12, f64::from(b2[1]) + 1.0, f64::from(b2[2]) + 0.5], true);
                    }
                }
            }
        }
    }
    // what the rest of the row holds: the newest version and its mode
    let mut best = (get_int(nbt, "mv", 0), get_int(nbt, "mode", 0));
    let mut newest = best.0;
    for k in -lo..=hi {
        if k == 0 {
            continue;
        }
        let mut p = pos;
        p[axis] += k;
        if let Some(other) = game.native_with_mod_block_entity(p, |e| (get_int(&e.nbt, "mv", 0), get_int(&e.nbt, "mode", 0))) {
            newest = newest.max(other.0);
            if other.0 > best.0 {
                best = other;
            }
        }
    }
    if amount_commit_in(pos, nbt, "mode", 0, 6) {
        // changed here (in the menu): this is now the newest setting of the row, however often the others were set
        put_int(nbt, "mv", newest + 1);
        // and the rotation of every tunnel in the row starts over
        for k in -lo..=hi {
            let mut p = pos;
            p[axis] += k;
            tunnel_turn_clear(p);
        }
        changed = true;
    } else if best.0 > get_int(nbt, "mv", 0) {
        // the newest setting in the row wins
        put_int(nbt, "mv", best.0);
        put_int(nbt, "mode", best.1);
        changed = true;
    }
    // every tunnel of the row carries the box; they all share the one mode
    let ctl = 1;
    if get_int(nbt, "ctl", -1) != ctl {
        put_int(nbt, "ctl", ctl);
        changed = true;
    }
    if changed {
        game.native_block_entity_sync(pos);
    }
}

// A flap at one end of the tunnel at `pos`: end 0 is the low side of the belt line, 1 the high side. `inward` is
// an item coming in (the flap starts at -1), otherwise going out (1).
fn tunnel_flap(game: &mut Game<'_>, pos: [i32; 3], end: usize, inward: bool) {
    let fa = format!("fa{}", end);
    let fd = format!("fd{}", end);
    let done = game
        .native_with_mod_block_entity(pos, move |e| {
            if e.id != TUNNEL_BE {
                return false;
            }
            let next = (get_int(&e.nbt, &fa, 0) + 1) % 1000000;
            put_int(&mut e.nbt, &fa, next);
            put_int(&mut e.nbt, &fd, if inward { -1 } else { 1 });
            true
        })
        .unwrap_or(false);
    if done {
        sfx(game, "create:funnel_flap", pos, 1.0, 1.0);
        game.native_block_entity_sync(pos);
    }
}

thread_local! {
    // where the flap swing of each tunnel end started on this client: counter seen, start time, direction
    static TUNNEL_FLAPS: std::cell::RefCell<std::collections::HashMap<([i32; 3], usize), (i32, f64, f32)>> =
        std::cell::RefCell::new(std::collections::HashMap::new());
}

// BeltTunnelRenderer: four flaps hang across each open end, pivoting at their top, easing back to rest.
fn tunnel_flaps_submit(game: &Game<'_>, pos: [i32; 3], state: BlockStateId, entity: &ModBlockEntity, draw: &mut BlockEntityDraw) {
    // a tunnel with no belt under it is only the plate: no flaps, no filters, no mode box
    if game.native_block_state_property(state, "shape").map(|v| v.to_string() == "closed").unwrap_or(false) {
        return;
    }
    let axis = game
        .native_block_state_property(state, "axis")
        .and_then(|v| tunnel_side_axis(&v.to_string()))
        .unwrap_or(0);
    let now = draw.game_time as f64 + f64::from(draw.partial);
    let belt_axis = if axis == 0 { 2 } else { 0 };
    for end in 0..2usize {
        // as in Create (updateTunnelConnections): where another tunnel stands in front, the end is open, no flap
        let mut ahead = [0i32; 3];
        ahead[belt_axis] = if end == 0 { -1 } else { 1 };
        if tunnel_end_cap(game, pos, ahead).is_some() {
            continue;
        }
        let counter = get_int(&entity.nbt, &format!("fa{}", end), 0);
        let dir = get_int(&entity.nbt, &format!("fd{}", end), 1) as f32;
        let value = TUNNEL_FLAPS.with(|m| {
            let mut m = m.borrow_mut();
            let slot = m.entry((pos, end)).or_insert((counter, now - 100000.0, dir));
            if slot.0 != counter {
                *slot = (counter, now, dir);
            }
            let age = now - slot.1;
            let v = 0.95f64.powf(age.max(0.0));
            if v < 0.001 {
                0.0
            } else {
                slot.2 * v as f32
            }
        });
        // the belt line is across the tunnel axis: z when the tunnel runs along x
        let turn = match (axis, end) {
            (0, 0) => 0.0,
            (0, _) => 180.0,
            (_, 0) => 90.0,
            _ => -90.0,
        };
        draw.push();
        draw.rotate_about([0.0, 1.0, 0.0], turn, [0.5, 0.5, 0.5]);
        for i in 0..4 {
            draw.push();
            draw.rotate_about([1.0, 0.0, 0.0], flap_angle(value, i), [0.0, 0.628125, 0.090625]);
            game.native_draw_block(draw, "create:tunnel_flap_part", &[]);
            draw.pop();
            draw.translate([-0.190625, 0.0, 0.0]);
        }
        draw.pop();
    }
    // the sides that have an output (the arms of a T or of the cross) hang a flap too, as in Create
    let shape = game.native_block_state_property(state, "shape").map(|v| v.to_string()).unwrap_or_default();
    if shape == "t_left" || shape == "t_right" || shape == "cross" {
        for sign in [-1i32, 1] {
            let mut side = [0i32; 3];
            side[axis] = sign;
            if tunnel_end_cap(game, pos, side).is_some() {
                continue;
            }
            // b6 of Create: the direction is positive, flipped when the axis is z
            let b6 = (sign > 0) ^ (axis == 2);
            let wanted = shape == "cross" || (shape == "t_left" && !b6) || (shape == "t_right" && b6);
            if !wanted {
                continue;
            }
            // the flap model hangs at the north end; turn it to the side it is on
            let turn = match (axis, sign) {
                (0, 1) => -90.0,
                (0, _) => 90.0,
                (_, 1) => 180.0,
                _ => 0.0,
            };
            draw.push();
            draw.rotate_about([0.0, 1.0, 0.0], turn, [0.5, 0.5, 0.5]);
            for i in 0..4 {
                draw.push();
                draw.rotate_about([1.0, 0.0, 0.0], flap_angle(0.0, i), [0.0, 0.628125, 0.090625]);
                game.native_draw_block(draw, "create:tunnel_flap_part", &[]);
                draw.pop();
                draw.translate([-0.190625, 0.0, 0.0]);
            }
            draw.pop();
        }
    }
    if state_is_brass_tunnel(game, state) {
        // the filters of the brass tunnel sit on its two faces along the axis, 13/16 up (BrassTunnelFilterSlot)
        for (key, face) in tunnel_filter_faces(game, pos, axis) {
            let flt = get_text(&entity.nbt, &format!("fl{}", key));
            filter_item_draw(game, draw, &flt, face, false, Some(13.0 / 16.0));
        }
    }
}

fn state_is_brass_tunnel(game: &Game<'_>, state: BlockStateId) -> bool {
    game.res.facts().get(state).name.to_string() == "create:brass_tunnel"
}

// ---- funnels: they move items between the block behind them and the block (or air) in front ----
// A funnel faces away from the block it sits on. Pulling (extracting off) it takes items lying in
// its mouth, or off a belt, depot or basin there, and puts them into the block behind it; extracting
// takes them out of a basin, depot or belt behind it and puts them into the block in front of it, or
// drops them. The andesite one moves one item at a time, the brass one up to sixteen, twice as often.
// Vanilla containers (chests, barrels, furnaces) work both ways, through the engine container calls.

fn funnel_brass(name: &str) -> Option<bool> {
    match name {
        "create:andesite_funnel" => Some(false),
        "create:brass_funnel" => Some(true),
        _ => None,
    }
}

fn direction_of(d: [i32; 3]) -> Direction {
    match d {
        [0, -1, 0] => Direction::Down,
        [0, 1, 0] => Direction::Up,
        [0, 0, -1] => Direction::North,
        [0, 0, 1] => Direction::South,
        [-1, 0, 0] => Direction::West,
        _ => Direction::East,
    }
}

// 1 basin, 2 depot, 3 belt piece, 0 anything else.
fn funnel_storage(game: &mut Game<'_>, p: [i32; 3]) -> u8 {
    let name = game.native_block(p);
    if name == BASIN_BLOCK {
        1
    } else if name == DEPOT_BLOCK {
        2
    } else if name == "create:belt" {
        3
    } else if name == DEPLOYER {
        4
    } else if name == "create:millstone" {
        5
    } else if name == "create:mechanical_crafter" {
        6
    } else {
        0
    }
}

// Takes up to `amount` items of the first stack the storage at `p` lets go of (a basin gives up only
// what it finished).
fn storage_take(game: &mut Game<'_>, p: [i32; 3], amount: u32, face: Direction, filter: &str) -> Option<(String, u32)> {
    let want = filter.to_string();
    match funnel_storage(game, p) {
        5 => {
            // the millstone gives up what it has milled (its output), never what waits to be milled
            let got = game
                .native_with_mod_block_entity(p, move |e| {
                    let mut out = pair_list(&e.nbt, "mo");
                    let i = out.iter().position(|st| want.is_empty() || st.0 == want)?;
                    let (item, count) = out[i].clone();
                    let t = count.min(amount);
                    if t == count {
                        out.remove(i);
                    } else {
                        out[i].1 -= t;
                    }
                    pair_store(&mut e.nbt, "mo", &out);
                    Some((item, t))
                })
                .flatten();
            if got.is_some() {
                game.native_block_entity_sync(p);
            }
            got
        }
        6 => None,
        1 => {
            let got = game
                .native_with_mod_block_entity(p, move |e| {
                    let mut out = bag_read(&e.nbt, "out");
                    let i = out.iter().position(|st| want.is_empty() || st.0 == want)?;
                    let (item, count) = out[i].clone();
                    let t = count.min(amount);
                    if t == count {
                        out.remove(i);
                    } else {
                        out[i].1 -= t;
                    }
                    bag_write(&mut e.nbt, "out", &out);
                    Some((item, t))
                })
                .flatten();
            if got.is_some() {
                game.native_block_entity_sync(p);
            }
            got
        }
        2 => {
            let got = game
                .native_with_mod_block_entity(p, move |e| {
                    let mut list = depot_list(&e.nbt);
                    let i = list.iter().position(|st| want.is_empty() || st.0 == want)?;
                    let (item, count) = list[i].clone();
                    let t = count.min(amount);
                    if t == count {
                        list.remove(i);
                    } else {
                        list[i].1 -= t;
                    }
                    depot_store(&mut e.nbt, &list);
                    Some((item, t))
                })
                .flatten();
            if got.is_some() {
                game.native_block_entity_sync(p);
            }
            got
        }
        3 => {
            let got = game
                .native_with_mod_block_entity(p, move |e| {
                    let mut v = belt_items(&e.nbt);
                    let i = v.iter().position(|b| want.is_empty() || b.item == want)?;
                    let item = v[i].item.clone();
                    let t = v[i].count.min(amount);
                    if t == v[i].count {
                        v.remove(i);
                    } else {
                        v[i].count -= t;
                    }
                    belt_store(&mut e.nbt, &v);
                    Some((item, t))
                })
                .flatten();
            if got.is_some() {
                game.native_block_entity_sync(p);
            }
            got
        }
        4 => {
            // DeployerItemHandler: the overflow comes out, and the held stack when the filter refuses it
            let got = game
                .native_with_mod_block_entity(p, move |e| {
                    let mut ov = pair_list(&e.nbt, "dov");
                    if let Some(i) = ov.iter().position(|st| want.is_empty() || st.0 == want) {
                        let (item, count) = ov[i].clone();
                        let t = count.min(amount);
                        if t == count {
                            ov.remove(i);
                        } else {
                            ov[i].1 -= t;
                        }
                        pair_store(&mut e.nbt, "dov", &ov);
                        return Some((item, t));
                    }
                    let fil = dep_filter(&e.nbt);
                    let (h, c) = dep_held(&e.nbt)?;
                    if fil.is_empty() || h == fil || !(want.is_empty() || h == want) {
                        return None;
                    }
                    let t = c.min(amount);
                    let dmg = dep_dmg(&e.nbt);
                    if t == c {
                        dep_set(&mut e.nbt, None, 0);
                    } else {
                        dep_set(&mut e.nbt, Some((h.clone(), c - t)), dmg);
                    }
                    Some((h, t))
                })
                .flatten();
            if got.is_some() {
                game.native_block_entity_sync(p);
            }
            got
        }
        _ => {
            // a chest, barrel, furnace and the like: the first slot its side `face` lets go of
            let dim = game.native_dimension().to_string();
            let Some(slots) = game.native_container_slots(&dim, p, face) else { return None };
            for slot in slots {
                if !slot.can_take {
                    continue;
                }
                let Some((have, name)) = slot.stack.as_ref().map(|st| (st.count, st.item.to_string())) else { continue };
                if !filter.is_empty() && name != filter {
                    continue;
                }
                if let Some(out) = game.native_extract_item(&dim, p, face, slot.slot, have.min(amount)) {
                    return Some((out.item.to_string(), out.count));
                }
            }
            None
        }
    }
}

// Puts what fits of a stack into the storage at `p` (a basin takes it as ingredients); returns how many
// went in.
fn storage_give(game: &mut Game<'_>, p: [i32; 3], item: &str, count: u32) -> u32 {
    match funnel_storage(game, p) {
        5 => mill_give(game, p, item, count),
        6 => crafter_group_give(game, p, item, count),
        1 => {
            let item = item.to_string();
            let added = game
                .native_with_mod_block_entity(p, move |e| {
                    let mut inb = bag_read(&e.nbt, "in");
                    let n = bag_add(&mut inb, &item, count);
                    if n > 0 {
                        bag_write(&mut e.nbt, "in", &inb);
                    }
                    n
                })
                .unwrap_or(0);
            if added > 0 {
                game.native_block_entity_sync(p);
            }
            added
        }
        2 => {
            let item = item.to_string();
            let added = game
                .native_with_mod_block_entity(p, move |e| {
                    let mut list = depot_list(&e.nbt);
                    let n = stacks_add(&mut list, &item, count, DEPOT_SLOTS);
                    if n > 0 {
                        depot_store(&mut e.nbt, &list);
                    }
                    n
                })
                .unwrap_or(0);
            if added > 0 {
                game.native_block_entity_sync(p);
            }
            added
        }
        3 => {
            if basin_give(game, p, item, count) {
                count
            } else {
                0
            }
        }
        4 => {
            // DeployerItemHandler.insertItem: only into the hand, when the filter lets the item in
            let max = dep_max_stack(game, item);
            let item = item.to_string();
            let added = game
                .native_with_mod_block_entity(p, move |e| {
                    if !dep_passes(&e.nbt, &item) {
                        return 0;
                    }
                    match dep_held(&e.nbt) {
                        None => {
                            let n = count.min(max);
                            dep_set(&mut e.nbt, Some((item.clone(), n)), 0);
                            n
                        }
                        Some((h, c)) if h == item && dep_dmg(&e.nbt) == 0 => {
                            let n = max.saturating_sub(c).min(count);
                            if n > 0 {
                                dep_set(&mut e.nbt, Some((h, c + n)), 0);
                            }
                            n
                        }
                        _ => 0,
                    }
                })
                .unwrap_or(0);
            if added > 0 {
                game.native_block_entity_sync(p);
            }
            added
        }
        _ => 0,
    }
}

// Hands a stack to the block at `p` through its side `face`: our own storage, a vanilla container, or
// (when `drop_ok`) the air, where the rest drops. Returns how many were taken.
// A click on a funnel. Only a wrench turns it between pulling in and taking out. A brass funnel takes any
// item as its filter (the same item again clears it), and an empty hand steps its count through 1, 2, 4, 8,
// 16, 32 and 64.
fn funnel_click(game: &mut Game<'_>, pos: [i32; 3], brass: bool, held: Option<&str>) {
    if held == Some("create:wrench") {
        let on_belt = game.native_block_property(pos, "on_belt").map(|v| v == "true").unwrap_or(false);
        let face = game.native_block_property(pos, "facing").and_then(|v| parse_dir(&v)).unwrap_or([0, 1, 0]);
        if on_belt && belt_funnel_pushes(game, pos, face).is_some() {
            say(game, "Funnel: on a straight belt it follows the belt's direction");
            return;
        }
        let now = game.native_block_property(pos, "unloading").map(|v| v == "true").unwrap_or(false);
        game.native_set_block_property(pos, "unloading", if now { "false" } else { "true" });
        sfx(game, "minecraft:block.iron_trapdoor.open", pos, 0.4, 1.4);
        say(game, if now { "Funnel: pulling items in" } else { "Funnel: taking items out" });
        return;
    }
    if !brass {
        return;
    }
    match held {
        Some(item) => {
            let item = item.to_string();
            let _ = game.native_with_mod_block_entity(pos, move |e| {
                e.nbt.insert(JavaString::from("flt"), Tag::String(JavaString::from(item.as_str())));
            });
            sfx(game, "minecraft:block.iron_trapdoor.close", pos, 0.4, 1.6);
            game.native_block_entity_sync(pos);
            say(game, "Brass funnel: filter set");
        }
        None => {
            let now = game.native_with_mod_block_entity(pos, |e| get_int(&e.nbt, "cnt", 16)).unwrap_or(16);
            let next = match now {
                1 => 2,
                2 => 4,
                4 => 8,
                8 => 16,
                16 => 32,
                32 => 64,
                _ => 1,
            };
            let _ = game.native_with_mod_block_entity(pos, move |e| put_int(&mut e.nbt, "cnt", next));
            say(game, &("Brass funnel: ".to_string() + &next.to_string() + " items at a time"));
        }
    }
}

fn funnel_deliver(game: &mut Game<'_>, p: [i32; 3], item: &str, count: u32, face: Direction, drop_ok: bool, drop_at: Option<([f64; 3], [f64; 3])>) -> u32 {
    if funnel_storage(game, p) != 0 {
        return storage_give(game, p, item, count);
    }
    let leftover = game.native_insert_item(p, face, stack_of(item, count));
    let rest = leftover.map(|st| st.count).unwrap_or(0).min(count);
    if rest > 0 && drop_ok && is_air(&game.native_block(p)) {
        let (at, vel) = drop_at.unwrap_or(([f64::from(p[0]) + 0.5, f64::from(p[1]) + 0.3, f64::from(p[2]) + 0.5], [0.0, 0.0, 0.0]));
        game.spawn_item(stack_of(item, rest), at, vel, 10);
        return count;
    }
    count - rest
}

// FunnelBlockEntity.flap: the flaps swing and the funnel clicks. `inward` is items coming in (the flaps start
// at -1), otherwise items going out (1). The client reads the counter to start its own swing.
fn funnel_flap(game: &mut Game<'_>, pos: [i32; 3], nbt: &mut Compound, inward: bool) {
    put_int(nbt, "fa", (get_int(nbt, "fa", 0) + 1) % 1000000);
    put_int(nbt, "fd", if inward { -1 } else { 1 });
    sfx(game, "create:funnel_flap", pos, 1.0, 1.0);
}

thread_local! {
    // where the flap swing of each funnel started on this client: counter seen, start time, direction
    static FLAPS: std::cell::RefCell<std::collections::HashMap<[i32; 3], (i32, f64, f32)>> =
        std::cell::RefCell::new(std::collections::HashMap::new());
}

// FlapStuffs.flapAngle: segment `i` of the four swings by its own multiple of the phase.
fn flap_angle(f: f32, i: i32) -> f32 {
    let k = if i == 3 { 1.5 } else { (i + 1) as f32 };
    let a = (1.0 - f.abs()) as f64 * std::f64::consts::PI * f64::from(k);
    let angle = (a.sin() as f32) * 30.0 * f;
    if f < 0.0 {
        angle * 0.5
    } else {
        angle
    }
}

// FunnelRenderer: four flaps hang across the mouth of a funnel that faces a side, each pivoting at its top
// and chasing back to rest (LerpedFloat chase to 0 at 0.05 a tick) after a flap.
fn funnel_flaps_submit(game: &Game<'_>, pos: [i32; 3], state: BlockStateId, entity: &ModBlockEntity, draw: &mut BlockEntityDraw) {
    let facing = game
        .native_block_state_property(state, "facing")
        .and_then(|v| parse_dir(&v.to_string()))
        .unwrap_or([0, 1, 0]);
    if facing[1] != 0 {
        return;
    }
    let now = draw.game_time as f64 + f64::from(draw.partial);
    let counter = get_int(&entity.nbt, "fa", 0);
    let dir = get_int(&entity.nbt, "fd", 1) as f32;
    let value = FLAPS.with(|m| {
        let mut m = m.borrow_mut();
        let slot = m.entry(pos).or_insert((counter, now - 100000.0, dir));
        if slot.0 != counter {
            // the first sight of a funnel only learns its counter: no swing for flaps long past
            *slot = (counter, now, dir);
        }
        let age = now - slot.1;
        let v = 0.95f64.powf(age.max(0.0));
        if v < 0.001 {
            0.0
        } else {
            slot.2 * v as f32
        }
    });
    let turn = match facing {
        [0, 0, -1] => 0.0,
        [0, 0, 1] => 180.0,
        [1, 0, 0] => -90.0,
        _ => 90.0,
    };
    // a funnel on a belt has the longer flap that hangs down over the belt (BELT_FUNNEL_FLAP); the short one left
    // a gap under it
    let on_belt = game.native_block_state_property(state, "on_belt").map(|v| v.to_string() == "true").unwrap_or(false);
    let flap_part = if on_belt { "create:belt_funnel_flap_part" } else { "create:funnel_flap_part" };
    draw.push();
    draw.rotate_about([0.0, 1.0, 0.0], turn, [0.5, 0.5, 0.5]);
    draw.translate([0.0046875, 0.0, -0.0625]);
    for i in 0..4 {
        draw.push();
        draw.rotate_about([1.0, 0.0, 0.0], flap_angle(value, i), [0.0, 0.625, 0.59375]);
        game.native_draw_block(draw, flap_part, &[]);
        draw.pop();
        draw.translate([-0.190625, 0.0, 0.0]);
    }
    draw.pop();
}

// FunnelBlockEntity.determineCurrentMode, for a funnel on a belt that runs along the way the funnel faces (a
// straight belt through it): the funnel pushes onto the belt when the belt carries things the way the funnel
// faces (away from what it sits on), and takes off the belt when the belt carries them back towards it. None when
// the belt runs across the funnel, is missing or stands still, where the wrench decides.
// A funnel on a belt that runs along the way it faces: Create's retracted shape (BeltFunnelBlock.getShapeForPosition),
// the funnel at the end of the belt with the curtain across its mouth.
fn belt_funnel_inline(game: &Game<'_>, pos: [i32; 3], facing: [i32; 3]) -> Option<Node> {
    if facing[1] != 0 {
        return None;
    }
    let node = node_at(game, [pos[0], pos[1] - 1, pos[2]])?;
    if node.kind != Kind::Belt || node.slope == 3 || node.front[1] != 0 || axis_of(node.front) != axis_of(facing) {
        return None;
    }
    Some(node)
}

fn belt_funnel_pushes(game: &mut Game<'_>, pos: [i32; 3], facing: [i32; 3]) -> Option<bool> {
    let below = [pos[0], pos[1] - 1, pos[2]];
    let node = belt_funnel_inline(game, pos, facing)?;
    let speed = game.native_with_mod_block_entity(below, |e| get_f32(&e.nbt, "speed")).unwrap_or(0.0);
    if speed.abs() < 1.0 {
        return None;
    }
    let sign = (if speed > 0.0 { 1.0f32 } else { -1.0 }) * belt_flip_of(&node);
    let moving = if sign > 0.0 { node.front } else { neg(node.front) };
    Some(moving == facing)
}

// One tick of a funnel on the server. True when the flaps moved, so clients should see it.
fn funnel_tick(game: &mut Game<'_>, pos: [i32; 3], nbt: &mut Compound) -> bool {
    if game.serving.is_none() && game.options.dedicated.is_none() {
        return false;
    }
    let name = game.native_block(pos);
    let Some(brass) = funnel_brass(&name) else { return false };
    let n = get_int(nbt, "ft", 0) + 1;
    put_int(nbt, "ft", n % 100000);
    if n % (if brass { 4 } else { 8 }) != 0 {
        return false;
    }
    let facing = game.native_block_property(pos, "facing").and_then(|v| parse_dir(&v)).unwrap_or([0, 1, 0]);
    let mut extracting = game.native_block_property(pos, "unloading").map(|v| v == "true").unwrap_or(false);
    // on a straight belt the belt's direction decides between taking in and putting out, and the model follows
    if game.native_block_property(pos, "on_belt").map(|v| v == "true").unwrap_or(false) {
        // the retracted model (curtain across the mouth) while the belt runs along the funnel
        let inline = belt_funnel_inline(game, pos, facing).is_some();
        if game.native_block_property(pos, "inline").map(|v| v == "true").unwrap_or(false) != inline {
            game.native_set_block_property(pos, "inline", if inline { "true" } else { "false" });
        }
        if let Some(push) = belt_funnel_pushes(game, pos, facing) {
            if push != extracting {
                game.native_set_block_property(pos, "unloading", if push { "true" } else { "false" });
                extracting = push;
            }
        }
    }
    let dim = game.dim.id().to_string();
    let powered = game.native_neighbor_signal(&dim, pos) > 0;
    let was = game.native_block_property(pos, "powered").map(|v| v == "true").unwrap_or(false);
    if powered != was {
        game.native_set_block_property(pos, "powered", if powered { "true" } else { "false" });
    }
    if powered {
        return false;
    }
    let attached = [pos[0] - facing[0], pos[1] - facing[1], pos[2] - facing[2]];
    let on_belt = game.native_block_property(pos, "on_belt").map(|v| v == "true").unwrap_or(false);
    // a belt funnel works on the belt below it instead of the block in front
    let mouth = if on_belt { [pos[0], pos[1] - 1, pos[2]] } else { [pos[0] + facing[0], pos[1] + facing[1], pos[2] + facing[2]] };
    // the brass funnel has a filter item and a count; the andesite one takes anything, one at a time
    let filter = if brass { get_text(nbt, "flt") } else { String::new() };
    let amount = if brass { get_int(nbt, "cnt", 16).clamp(1, 64) as u32 } else { 1 };
    if extracting {
        if let Some((item, count)) = storage_take(game, attached, amount, direction_of(facing), &filter) {
            // What the funnel cannot hand on drops where its flaps hang (a horizontal funnel's flaps are 0.094 behind
            // the middle of the block, in the open side) and falls straight down; a vertical funnel drops its
            // item straight out of its opening.
            let out = if facing[1] == 0 {
                (
                    [
                        // just outside the mouth, so it clears the funnel's own body and falls straight down
                        // the middle of the funnel, in the open half of its block (the closed half is solid), so it
                        // does not get shoved aside
                        f64::from(pos[0]) + 0.5 + f64::from(facing[0]) * 0.12,
                        f64::from(pos[1]) + 0.2,
                        f64::from(pos[2]) + 0.5 + f64::from(facing[2]) * 0.12,
                    ],
                    // it falls straight down, not out to the side
                    [0.0, 0.0, 0.0],
                )
            } else {
                (
                    [f64::from(pos[0]) + 0.5, f64::from(pos[1]) + 0.5 + f64::from(facing[1]) * 0.62, f64::from(pos[2]) + 0.5],
                    [0.0, 0.0, 0.0],
                )
            };
            // (onto a belt it is handed to the belt, never dropped beside it)
            let accepted = funnel_deliver(game, mouth, &item, count, direction_of(neg(facing)), !on_belt, Some(out));
            if accepted < count {
                funnel_deliver(game, attached, &item, count - accepted, direction_of(facing), false, None);
            }
            if accepted > 0 {
                sfx(game, "minecraft:entity.item.pickup", pos, 0.2, 1.6);
                funnel_flap(game, pos, nbt, false);
                return true;
            }
        }
        return false;
    }
    // pulling in: first anything lying in the mouth, then a belt, depot or basin there
    let (x, y, z) = (f64::from(mouth[0]), f64::from(mouth[1]), f64::from(mouth[2]));
    let found = game.native_item_entities(&dim, [x, y, z], [x + 1.0, y + 1.0, z + 1.0]);
    let across = [(axis_of(facing) + 1) % 3, (axis_of(facing) + 2) % 3];
    for e in found {
        if e.stack.count == 0 {
            continue;
        }
        // only what lies near the middle of the mouth is taken, as in Java
        if across.iter().any(|a| (e.position[*a] - (f64::from(mouth[*a]) + 0.5)).abs() > 0.3) {
            continue;
        }
        let item = e.stack.item.to_string();
        if !filter.is_empty() && item != filter {
            continue;
        }
        let t = e.stack.count.min(amount);
        let accepted = funnel_deliver(game, attached, &item, t, direction_of(facing), false, None);
        if accepted > 0 {
            let mut rest = e.stack.clone();
            rest.count -= accepted;
            let _ = game.native_set_item_entity(&dim, e.id, rest);
            sfx(game, "minecraft:entity.item.pickup", pos, 0.2, 1.6);
            funnel_flap(game, pos, nbt, true);
            return true;
        }
    }
    if let Some((item, count)) = storage_take(game, mouth, amount, direction_of(neg(facing)), &filter) {
        let accepted = funnel_deliver(game, attached, &item, count, direction_of(facing), false, None);
        if accepted < count {
            funnel_deliver(game, mouth, &item, count - accepted, direction_of(neg(facing)), false, None);
        }
        if accepted > 0 {
            sfx(game, "minecraft:entity.item.pickup", pos, 0.2, 1.6);
            funnel_flap(game, pos, nbt, true);
            return true;
        }
    }
    false
}

// ---- the blaze burner: fed with fuel it heats a basin above it ----

const BURNER_BLOCK: &str = "create:blaze_burner";
const BURNER_BE: &str = "create:blaze_burner_be";

// How many ticks one item burns in a blaze burner (a blaze cake lasts and superheats).
fn burner_fuel_time(item: &str) -> i32 {
    match item {
        "minecraft:coal_block" => 16000,
        "minecraft:coal" | "minecraft:charcoal" => 1600,
        "minecraft:blaze_rod" => 2400,
        "minecraft:dried_kelp_block" => 4000,
        "minecraft:stick" => 100,
        "create:blaze_cake" => 6000,
        _ => {
            if item.ends_with("_planks") || item.ends_with("_log") || item.ends_with("_wood") {
                300
            } else {
                0
            }
        }
    }
}

// Feeds the burner one item of the held stack. True when it took it.
fn burner_click(game: &mut Game<'_>, pos: [i32; 3]) -> bool {
    let Some(h) = game.held().cloned() else { return false };
    let item = h.item.to_string();
    let time = burner_fuel_time(&item);
    if time == 0 || h.count == 0 {
        return false;
    }
    let cake = item == "create:blaze_cake";
    let _ = game.native_with_mod_block_entity(pos, move |e| {
        let fuel = (get_int(&e.nbt, "fuel", 0) + time).min(24000);
        put_int(&mut e.nbt, "fuel", fuel);
        if cake {
            put_int(&mut e.nbt, "sup", 1);
        }
    });
    if h.count > 1 {
        let mut rest = h.clone();
        rest.count -= 1;
        *game.held_mut() = Some(rest);
    } else {
        *game.held_mut() = None;
    }
    sfx(game, "minecraft:item.firecharge.use", pos, 0.5, 1.0);
    game.native_block_entity_sync(pos);
    true
}

// One tick of a burner on the server: the fuel burns down and flames rise while it burns.
fn burner_tick(game: &mut Game<'_>, pos: [i32; 3], nbt: &mut Compound) -> bool {
    if game.serving.is_none() && game.options.dedicated.is_none() {
        return false;
    }
    let fuel = get_int(nbt, "fuel", 0);
    if fuel <= 0 {
        return false;
    }
    put_int(nbt, "fuel", fuel - 1);
    if fuel % 6 == 0 {
        let at = [f64::from(pos[0]) + 0.5, f64::from(pos[1]) + 0.9, f64::from(pos[2]) + 0.5];
        game.native_flame_particle(at, false);
    }
    // the fire of the burner crackles with the flames
    if fuel % 30 == 0 {
        sfx(game, "minecraft:block.fire.ambient", pos, 0.35, 0.9 + 0.2 * fan_rand());
    }
    if fuel == 1 {
        put_int(nbt, "sup", 0);
        return true;
    }
    false
}

fn burner_submit(game: &Game<'_>, entity: &ModBlockEntity, draw: &mut BlockEntityDraw) {
    let fuel = get_int(&entity.nbt, "fuel", 0);
    let part = if fuel <= 0 {
        "create:blaze_head_inert"
    } else if get_int(&entity.nbt, "sup", 0) == 1 {
        "create:blaze_head_super"
    } else if fuel > 2000 {
        "create:blaze_head_active"
    } else {
        "create:blaze_head_idle"
    };
    let t = draw.game_time as f64 + f64::from(draw.partial);
    let bob = (0.02 * (t * 0.08).sin()) as f32;
    // the flame rods around the blaze: short while it idles, tall while it burns, white-hot when superheated
    let rods = if fuel <= 0 {
        "create:blaze_rods_small_part"
    } else if get_int(&entity.nbt, "sup", 0) == 1 {
        "create:blaze_rods_super_part"
    } else if fuel > 2000 {
        "create:blaze_rods_large_part"
    } else {
        "create:blaze_rods_small_part"
    };
    draw.push();
    draw.translate([0.0, bob, 0.0]);
    game.native_draw_block(draw, part, &[]);
    draw.pop();
    game.native_draw_block(draw, rods, &[]);
}

const EMPTY_BURNER: &str = "create:empty_blaze_burner";

// A blaze spawn egg on an empty blaze burner puts a blaze in it (Create catches one with the burner; there is
// no hook for using an item on a mob here). True when it was done.
fn burner_fill(game: &mut Game<'_>, pos: [i32; 3]) -> bool {
    let Some(h) = game.held().cloned() else { return false };
    if &*h.item != "minecraft:blaze_spawn_egg" || h.count == 0 {
        return false;
    }
    let Some(state) = game.pack.assets.registry.default_state(BURNER_BLOCK) else { return false };
    let dim = game.dim.id().to_string();
    if !game.native_set_block(&dim, pos, state, 3) {
        return false;
    }
    take_held(game, 1);
    sfx(game, "minecraft:entity.blaze.ambient", pos, 0.8, 1.0);
    true
}

// ---- the mixer: two blocks above a basin it mixes what lies in it ----

struct MixRecipe {
    // each ingredient is a list of items that may stand in for each other (a tag), and how many are used
    inputs: Vec<(&'static [&'static str], u32)>,
    outputs: Vec<(&'static str, u32)>,
    fluid_in: Option<(&'static str, i32)>,
    fluid_out: Option<(&'static str, i32)>,
    // 0 none, 1 heated, 2 superheated
    heat: u8,
}

const PULPIFIABLE: &[&str] = &[
    "minecraft:bamboo",
    "minecraft:sugar_cane",
    "minecraft:oak_sapling",
    "minecraft:spruce_sapling",
    "minecraft:birch_sapling",
    "minecraft:jungle_sapling",
    "minecraft:acacia_sapling",
    "minecraft:dark_oak_sapling",
    "minecraft:cherry_sapling",
    "minecraft:mangrove_propagule",
];

// The mixing recipes of Create 6.0.10 that this port can run (milk, chocolate, honey and tea need fluids it lacks).
fn mixing_recipes() -> Vec<MixRecipe> {
    vec![
        MixRecipe {
            inputs: vec![(alts(&["minecraft:andesite"]), 1), (alts(&["minecraft:iron_nugget"]), 1)],
            outputs: vec![("create:andesite_alloy", 1)],
            fluid_in: None,
            fluid_out: None,
            heat: 0,
        },
        MixRecipe {
            inputs: vec![(alts(&["minecraft:andesite"]), 1), (alts(&["create:zinc_nugget"]), 1)],
            outputs: vec![("create:andesite_alloy", 1)],
            fluid_in: None,
            fluid_out: None,
            heat: 0,
        },
        MixRecipe {
            inputs: vec![(alts(&["minecraft:copper_ingot"]), 1), (alts(&["create:zinc_ingot"]), 1)],
            outputs: vec![("create:brass_ingot", 2)],
            fluid_in: None,
            fluid_out: None,
            heat: 1,
        },
        MixRecipe {
            inputs: vec![(PULPIFIABLE, 4)],
            outputs: vec![("create:pulp", 1)],
            fluid_in: Some(("water", 250)),
            fluid_out: None,
            heat: 0,
        },
        MixRecipe {
            inputs: vec![(alts(&["create:wheat_flour"]), 1)],
            outputs: vec![("create:dough", 1)],
            fluid_in: Some(("water", 1000)),
            fluid_out: None,
            heat: 0,
        },
        MixRecipe {
            inputs: vec![(alts(&["minecraft:dirt", "minecraft:coarse_dirt", "minecraft:rooted_dirt"]), 1)],
            outputs: vec![("minecraft:mud", 1)],
            fluid_in: Some(("water", 250)),
            fluid_out: None,
            heat: 0,
        },
        MixRecipe {
            inputs: vec![(alts(&["minecraft:cobblestone", "minecraft:mossy_cobblestone", "minecraft:cobbled_deepslate"]), 1)],
            outputs: vec![],
            fluid_in: None,
            fluid_out: Some(("lava", 50)),
            heat: 2,
        },
    ]
}

fn alts(list: &'static [&'static str]) -> &'static [&'static str] {
    list
}

fn alt_total(bag: &[(String, u32)], alts: &[&str]) -> u32 {
    alts.iter().map(|a| bag_total(bag, a)).sum()
}

fn alt_take(bag: &mut Vec<(String, u32)>, alts: &[&str], count: u32) {
    let mut left = count;
    for a in alts {
        let have = bag_total(bag, a).min(left);
        if have > 0 {
            bag_take(bag, a, have);
            left -= have;
        }
    }
}

// Until the blaze burner exists a lit campfire, lava or fire under the basin counts as heat.
fn basin_heat(game: &mut Game<'_>, basin: [i32; 3]) -> u8 {
    let below = [basin[0], basin[1] - 1, basin[2]];
    let name = game.native_block(below);
    if name == BURNER_BLOCK {
        let (fuel, sup) = game.native_with_mod_block_entity(below, |e| (get_int(&e.nbt, "fuel", 0), get_int(&e.nbt, "sup", 0))).unwrap_or((0, 0));
        if fuel > 0 {
            return if sup == 1 { 2 } else { 1 };
        }
    }
    if name == "minecraft:lava" || name == "minecraft:fire" || name == "minecraft:soul_fire" {
        return 1;
    }
    if name == "minecraft:campfire" || name == "minecraft:soul_campfire" {
        return if game.native_block_property(below, "lit").map(|v| v == "true").unwrap_or(false) { 1 } else { 0 };
    }
    0
}

fn find_mixing(inb: &[(String, u32)], outb: &[(String, u32)], tank: (&str, i32), heat: u8) -> Option<MixRecipe> {
    for r in mixing_recipes() {
        if r.heat > heat {
            continue;
        }
        if !r.inputs.iter().all(|(alts, n)| alt_total(inb, alts) >= *n) {
            continue;
        }
        let (tf, ta) = tank;
        let mut left = ta;
        if let Some((f, a)) = r.fluid_in {
            if tf != f || ta < a {
                continue;
            }
            left -= a;
        }
        if let Some((f, a)) = r.fluid_out {
            if (left > 0 && tf != f) || left + a > BASIN_CAP {
                continue;
            }
        }
        // the results have to fit
        let mut trial_in: Vec<(String, u32)> = inb.to_vec();
        for (alts, n) in r.inputs.iter() {
            alt_take(&mut trial_in, alts, *n);
        }
        let mut trial_out: Vec<(String, u32)> = outb.to_vec();
        let fits = r.outputs.iter().all(|(item, n)| bag_add(&mut trial_out, item, *n) == *n);
        if fits {
            return Some(r);
        }
    }
    None
}

// The mixer stops: the basin stops turning its items and the run starts over.
fn mixer_stop(game: &mut Game<'_>, nbt: &mut Compound, basin: [i32; 3], present: bool) -> bool {
    if present {
        basin_mix_flag(game, basin, false);
    }
    if get_f32(nbt, "mp") > 0.0 {
        put_f32(nbt, "mp", 0.0);
        return true;
    }
    false
}

// One tick of the mixer on the server. "mp" is how far the run has got (0 when idle). True when the
// clients need a fresh picture (always while it runs, and once when it stops).
fn mixer_tick(game: &mut Game<'_>, pos: [i32; 3], nbt: &mut Compound, speed: f32) -> bool {
    if game.serving.is_none() && game.options.dedicated.is_none() {
        return false;
    }
    let basin = [pos[0], pos[1] - 2, pos[2]];
    let mp = get_f32(nbt, "mp");
    let rpm = speed.abs();
    let present = game.native_block(basin) == BASIN_BLOCK;
    if !present || rpm < 1.0 {
        return mixer_stop(game, nbt, basin, present);
    }
    let Some((inb, outb, tf, ta)) =
        game.native_with_mod_block_entity(basin, |e| (bag_read(&e.nbt, "in"), bag_read(&e.nbt, "out"), get_text(&e.nbt, "fl"), get_int(&e.nbt, "fa", 0)))
    else {
        return mixer_stop(game, nbt, basin, present);
    };
    let heat = basin_heat(game, basin);
    let Some(recipe) = find_mixing(&inb, &outb, (tf.as_str(), ta), heat) else {
        return mixer_stop(game, nbt, basin, present);
    };
    if mp == 0.0 {
        basin_mix_flag(game, basin, true);
    }
    let next = mp + (rpm / 16.0).clamp(1.0, 5.0);
    if (mp as i32) / 10 != (next as i32) / 10 {
        sfx(game, "minecraft:block.grindstone.use", pos, 0.2, 1.0);
    }
    if next >= MIX_UNITS {
        sfx(game, "minecraft:block.brewing_stand.brew", pos, 0.5, 1.0);
        let _ = game.native_with_mod_block_entity(basin, |e| {
            let mut inb = bag_read(&e.nbt, "in");
            let mut outb = bag_read(&e.nbt, "out");
            for (alts, n) in recipe.inputs.iter() {
                alt_take(&mut inb, alts, *n);
            }
            for (item, n) in recipe.outputs.iter() {
                bag_add(&mut outb, item, *n);
            }
            bag_write(&mut e.nbt, "in", &inb);
            bag_write(&mut e.nbt, "out", &outb);
            let mut fluid = get_text(&e.nbt, "fl");
            let mut amount = get_int(&e.nbt, "fa", 0);
            if let Some((_, n)) = recipe.fluid_in {
                amount -= n;
            }
            if let Some((f, n)) = recipe.fluid_out {
                fluid = f.to_string();
                amount += n;
            }
            fluid_put(&mut e.nbt, &fluid, amount.max(0));
            put_int(&mut e.nbt, "mix", 0);
        });
        game.native_block_entity_sync(basin);
        put_f32(nbt, "mp", 0.0);
        return true;
    }
    put_f32(nbt, "mp", next);
    // what lies in the basin, for the item particles of the window (renderParticles)
    let names: Vec<String> = inb.iter().map(|(i, _)| i.clone()).collect();
    put_text(nbt, "mq", &names.join(";"));
    if (next as i32) % 3 == 0 {
        let at = [f64::from(basin[0]) + 0.5, f64::from(basin[1]) + 0.75, f64::from(basin[2]) + 0.5];
        puff(game, horizon_client::particles::ParticleType::Splash, at);
    }
    true
}

// The mixer on screen: its cog inside turns about the vertical axis whenever it is powered, the pole
// comes through the top and the whisk below spins; while it mixes they go down into the basin.
fn mixer_submit(
    game: &Game<'_>,
    pos: [i32; 3],
    _state: BlockStateId,
    entity: &ModBlockEntity,
    draw: &mut BlockEntityDraw,
) {
    let speed = f64::from(get_f32(&entity.nbt, "speed"));
    let t = draw.game_time as f64 + f64::from(draw.partial);
    let offset = if (pos[0] + pos[2]).rem_euclid(2) == 0 { 22.5 } else { 0.0 };
    draw.push();
    draw.rotate_about([0.0, 1.0, 0.0], ((speed * 0.3 * t) % 360.0 + offset) as f32, [0.5, 0.5, 0.5]);
    game.native_draw_block(draw, "create:mixer_cog_part", &[("axis", "y")]);
    draw.pop();
    let mp = f64::from(get_f32(&entity.nbt, "mp"));
    // splash and the mixing sound are made in the window game (client_fx) from this state
    if speed.abs() >= 1.0 && mp > 0.0 {
        fx_register(pos, &entity.nbt);
    }
    // down in the first fifth of the run, hold, up in the last fifth
    let lift = (mp.min(MIX_UNITS as f64 - mp) / 20.0).clamp(0.0, 1.0);
    let eased = lift * lift * (3.0 - 2.0 * lift);
    // Create's getRenderedHeadOffset: the pole and head hang 7/16 below the block even when idle, and
    // go one more block down while the run goes (so the whisk reaches into the basin, not above it)
    let drop = (eased * 1.0 + 7.0 / 16.0) as f32;
    draw.push();
    draw.translate([0.0, -drop, 0.0]);
    game.native_draw_block(draw, "create:mixer_pole_part", &[]);
    draw.pop();
    let spin = (t * speed * 0.6) % 360.0;
    draw.push();
    draw.translate([0.0, -drop, 0.0]);
    draw.rotate_about([0.0, 1.0, 0.0], spin as f32, [0.5, 0.5, 0.5]);
    game.native_draw_block(draw, "create:mixer_head_part", &[]);
    draw.pop();
}

// The basin on screen: what is in it floats in a ring and turns round while the mixer works.
fn basin_submit(game: &Game<'_>, pos: [i32; 3], entity: &ModBlockEntity, draw: &mut BlockEntityDraw) {
    let fl = get_text(&entity.nbt, "fl");
    let amt = get_int(&entity.nbt, "fa", 0);
    if amt > 0 && matches!(fl.as_str(), "water" | "lava" | "milk") {
        let level = ((amt * 8 + BASIN_CAP - 1) / BASIN_CAP).clamp(1, 8).to_string();
        draw.push();
        draw.translate([0.125, 0.25, 0.125]);
        draw.scale([0.75, 0.6, 0.75]);
        game.native_draw_block(draw, "create:fluid_level_part", &[("ext", "0"), ("fluid", fl.as_str()), ("level", level.as_str())]);
        draw.pop();
    }
    let mut shown = bag_read(&entity.nbt, "in");
    shown.extend(bag_read(&entity.nbt, "out"));
    shown.truncate(6);
    if shown.is_empty() {
        return;
    }
    let mixing = get_int(&entity.nbt, "mix", 0) == 1;
    let t = draw.game_time as f64 + f64::from(draw.partial);
    let turn = if mixing { t * 0.35 } else { 0.0 };
    let n = shown.len();
    for (k, (item, count)) in shown.iter().enumerate() {
        let a = turn + (k as f64) * std::f64::consts::TAU / (n as f64);
        let r = if n > 1 { 0.2 } else { 0.0 };
        let bob = 0.015 * (t * 0.15 + k as f64).sin();
        let stack = ItemStack { item: Arc::from(item.as_str()), count: *count, damage: 0, extra: None };
        let is_block = game.pack.assets.registry.default_state(item).is_some();
        draw.push();
        draw.translate([(0.5 + r * a.cos()) as f32, (0.45 + bob) as f32, (0.5 + r * a.sin()) as f32]);
        if !is_block {
            draw.rotate_about([1.0, 0.0, 0.0], 90.0, [0.0, 0.0, 0.0]);
        }
        game.native_draw_item(draw, &stack, DisplayContext::Ground, None, pos[0] ^ pos[2] ^ (k as i32));
        draw.pop();
    }
}

// ---- redstone: a clutch lets go while powered, a gearshift turns the other way, a press presses without items ----

fn redstone_sync(game: &mut Game<'_>, pos: [i32; 3]) {
    let dim = game.dim.id().to_string();
    let on = game.native_neighbor_signal(&dim, pos) > 0;
    let want = if on { "true" } else { "false" };
    let same = game.native_block_property(pos, "powered").map(|v| v == want).unwrap_or(true);
    if !same {
        game.native_set_block_property(pos, "powered", want);
    }
}

// ---- chain drives: the piece shown follows the neighbours in the chain ----
// A chain runs along one axis across the shaft. The end piece has its neighbour on the negative
// side, the start piece on the positive side, the middle on both.

// The value of axis_along_first that makes the chain of a drive with this axis run along `line`.
fn chain_first_towards(axis: usize, line: usize) -> bool {
    let low = (0..3).find(|a| *a != axis).unwrap_or(0);
    line == low
}

fn chain_part(game: &mut Game<'_>, pos: [i32; 3], me: &Node) {
    let line = me.chain_axis();
    let mut has = [false, false];
    for (i, sgn) in [-1, 1].iter().enumerate() {
        let mut p = pos;
        p[line] += *sgn;
        if let Some(n) = node_at(game, p) {
            // the neighbour may face another way; its own chain line has to point back at this drive
            if n.is_chain() && n.chain_axis() == line {
                has[i] = true;
            }
        }
    }
    let want = match (has[0], has[1]) {
        (true, true) => "middle",
        (true, false) => "end",
        (false, true) => "start",
        _ => "none",
    };
    if want == "none" {
        // Like Java: a drive that is not linked turns its chain line towards a chain drive beside it that
        // already runs along that line, or towards one that is not linked either (that one turns back),
        // as long as the neighbour shaft does not run along the line.
        for a in 0..3 {
            if a == me.axis {
                continue;
            }
            for sgn in [-1, 1] {
                let mut p = pos;
                p[a] += sgn;
                let Some(n) = node_at(game, p) else { continue };
                if !n.is_chain() || n.axis == a {
                    continue;
                }
                let alone = game.native_block_property(p, "part").map(|v| v == "none").unwrap_or(false);
                if n.chain_axis() != a && !alone {
                    continue;
                }
                let first = chain_first_towards(me.axis, a);
                if first != me.first {
                    game.native_set_block_property(pos, "axis_along_first", if first { "true" } else { "false" });
                }
                return;
            }
        }
    }
    let same = game.native_block_property(pos, "part").map(|v| v == want).unwrap_or(true);
    if !same {
        game.native_set_block_property(pos, "part", want);
    }
}

// ---- stress ----

fn motor_rpm(nbt: &Compound) -> i32 {
    get_int(nbt, "rpm", MOTOR_DEFAULT_RPM)
}

// The rpm a source wants to turn at.
fn source_target(game: &Game<'_>, pos: [i32; 3], me: &Node, nbt: &Compound) -> f32 {
    match me.kind {
        Kind::Motor => motor_rpm(nbt) as f32,
        Kind::Crank => {
            let now = game.ticks as i32;
            if get_int(nbt, "until", now.wrapping_sub(1)).wrapping_sub(now) > 0 {
                CRANK_RPM
            } else {
                0.0
            }
        }
        Kind::Handle => {
            let now = game.ticks as i32;
            if get_int(nbt, "until", now.wrapping_sub(1)).wrapping_sub(now) > 0 {
                if get_int(nbt, "hdir", 1) >= 0 {
                    HANDLE_RPM
                } else {
                    -HANDLE_RPM
                }
            } else {
                0.0
            }
        }
        Kind::Wheel | Kind::LargeWheel => wheel_rpm(game, pos, me),
        Kind::Powered => powered_target(game, pos, nbt),
        Kind::Windmill => windmill_rpm(nbt),
        _ => 0.0,
    }
}

// Walks the network around the source at `pos` (turning at `target` rpm) and returns
// (stress asked for, stress available).
fn analyse(game: &mut Game<'_>, pos: [i32; 3], me: &Node, target: f32) -> (i32, i32) {
    let mut seen: HashSet<[i32; 3]> = HashSet::new();
    seen.insert(pos);
    let mut queue: Vec<([i32; 3], Node, f32)> = vec![(pos, *me, target)];
    let mut load = 0i32;
    let mut cap = 0i32;
    let mut i = 0;
    while i < queue.len() && queue.len() < NET_LIMIT {
        let (p, node, speed) = queue[i];
        i += 1;
        if node.kind.is_source() {
            let tgt = if p == pos {
                target
            } else {
                read_neighbour(game, p).map(|r| r.target).unwrap_or(0.0)
            };
            let own_cap = if node.kind == Kind::Powered { powered_cap(p) } else { node.kind.capacity(tgt) };
            cap = cap.saturating_add(own_cap);
        }
        load = load.saturating_add((node.kind.impact() as f32 * speed.abs()) as i32);
        for d in offsets(&node) {
            let q = [p[0] + d[0], p[1] + d[1], p[2] + d[2]];
            if seen.contains(&q) {
                continue;
            }
            let Some(mut nb) = node_at(game, q) else { continue };
            let Some(f) = link(&nb, neg(d), &node) else { continue };
            nb.src = neg(d);
            if nb.kind == Kind::Sequenced {
                if let Some(r) = read_neighbour(game, q) {
                    nb.modi = r.modi;
                }
            }
            seen.insert(q);
            queue.push((q, nb, speed * f));
        }
    }
    (load, cap)
}

// Minecrafts colour-code prefix, built without a literal so the module has no escapes.
fn sect() -> String {
    char::from(0xA7u8).to_string()
}

// ---- the mechanical press ----
// A turning press lowers its head once per turn of its shaft. When the head is at the bottom it
// presses every item lying in the two blocks under the press (put a block two below it and drop
// the items on it). The recipes are Create pressing recipes.

fn pressing(item: &str) -> Option<&'static str> {
    match item {
        "minecraft:iron_ingot" => Some("create:iron_sheet"),
        "minecraft:copper_ingot" => Some("create:copper_sheet"),
        "minecraft:gold_ingot" => Some("create:golden_sheet"),
        "create:brass_ingot" => Some("create:brass_sheet"),
        "create:pulp" => Some("create:cardboard"),
        "minecraft:sugar_cane" => Some("minecraft:paper"),
        // sequenced assembly: the pressing steps of the sturdy sheet
        "create:unprocessed_obsidian_sheet_s1" => Some("create:unprocessed_obsidian_sheet_s2"),
        "create:unprocessed_obsidian_sheet_s2" => Some("create:sturdy_sheet"),
        _ => None,
    }
}

// Whether something pressable lies under the press: on a depot one or two blocks down, or on the ground.
fn pressable_below(game: &mut Game<'_>, pos: [i32; 3]) -> bool {
    for below in [1, 2] {
        let p = [pos[0], pos[1] - below, pos[2]];
        if game.native_block(p) == DEPOT_BLOCK {
            let any = game
                .native_with_mod_block_entity(p, |e| depot_list(&e.nbt).iter().any(|st| pressing(&st.0).is_some()))
                .unwrap_or(false);
            if any {
                return true;
            }
        }
    }
    for below in [1, 2] {
        let p = [pos[0], pos[1] - below, pos[2]];
        if let Some(items) = belt_items_at(game, p) {
            if items.iter().any(|b| pressing(&b.item).is_some() && (b.p - 0.5).abs() < 0.12) {
                return true;
            }
        }
    }
    let dim = game.dim.id().to_string();
    let (x, y, z) = (f64::from(pos[0]), f64::from(pos[1]), f64::from(pos[2]));
    let found = game.native_item_entities(&dim, [x, y - 2.0, z], [x + 1.0, y, z + 1.0]);
    found.iter().any(|e| pressing(&e.stack.item).is_some())
}

// Presses one item of the stack on the belt piece or depot at `p`. True when one was pressed.
fn press_one(game: &mut Game<'_>, p: [i32; 3]) -> bool {
    if game.native_block(p) == "create:belt" {
        let done = game
            .native_with_mod_block_entity(p, |e| {
                let mut v = belt_items(&e.nbt);
                let mut hit = false;
                let mut found: Option<usize> = None;
                for (i, b) in v.iter().enumerate() {
                    if (b.p - 0.5).abs() >= 0.12 {
                        continue;
                    }
                    if pressing(&b.item).is_some() {
                        found = Some(i);
                        break;
                    }
                }
                if let Some(i) = found {
                    if let Some(r) = pressing(&v[i].item) {
                        // one item at a time: the rest of the stack stays as it is
                        if v[i].count > 1 {
                            v[i].count -= 1;
                            let extra = BeltItem { item: r.to_string(), count: 1, p: (v[i].p + 0.05).min(1.0), moving: v[i].moving, pt: 0, pm: 0 };
                            v.push(extra);
                        } else {
                            v[i].item = r.to_string();
                        }
                        hit = true;
                    }
                }
                if hit {
                    belt_store(&mut e.nbt, &v);
                }
                hit
            })
            .unwrap_or(false);
        if done {
            game.native_block_entity_sync(p);
            return true;
        }
    }
    if game.native_block(p) == DEPOT_BLOCK {
        let (hit, spill) = game
            .native_with_mod_block_entity(p, |e| {
                let mut list = depot_list(&e.nbt);
                let mut hit = false;
                let mut spill: Option<String> = None;
                for i in 0..list.len() {
                    if let Some(r) = pressing(&list[i].0) {
                        // one item at a time: the rest of the stack stays, the pressed item takes a slot
                        if list[i].1 > 1 {
                            list[i].1 -= 1;
                            let joins = list.iter().any(|st| st.0 == r && st.1 < 64);
                            if joins || list.len() < DEPOT_SLOTS {
                                list.push((r.to_string(), 1));
                            } else {
                                spill = Some(r.to_string());
                            }
                        } else {
                            list[i].0 = r.to_string();
                        }
                        hit = true;
                        break;
                    }
                }
                if hit {
                    merge_same(&mut list);
                    depot_store(&mut e.nbt, &list);
                }
                (hit, spill)
            })
            .unwrap_or((false, None));
        if let Some(r) = spill {
            let at = [f64::from(p[0]) + 0.5, f64::from(p[1]) + 1.0, f64::from(p[2]) + 0.5];
            game.spawn_item(stack_of(&r, 1), at, [0.12, 0.15, 0.0], 10);
        }
        if hit {
            game.native_block_entity_sync(p);
            return true;
        }
    }
    false
}

// The head hits the bottom: press one item, the first it finds (belt or depot one block down, then two,
// then something lying on the ground), and nothing more.
// What the head would press: the first pressable item under it, how far down it lies, and whether it is on a belt.
fn press_target(game: &mut Game<'_>, pos: [i32; 3]) -> Option<(String, i32, bool)> {
    for below in [1, 2] {
        let p = [pos[0], pos[1] - below, pos[2]];
        if game.native_block(p) == DEPOT_BLOCK {
            let hit = game
                .native_with_mod_block_entity(p, |e| depot_list(&e.nbt).iter().find(|st| pressing(&st.0).is_some()).map(|st| st.0.clone()))
                .unwrap_or(None);
            if let Some(item) = hit {
                return Some((item, below, false));
            }
        }
        if let Some(items) = belt_items_at(game, p) {
            if let Some(b) = items.iter().find(|b| pressing(&b.item).is_some() && (b.p - 0.5).abs() < 0.12) {
                return Some((b.item.clone(), below, true));
            }
        }
    }
    let dim = game.dim.id().to_string();
    let (x, y, z) = (f64::from(pos[0]), f64::from(pos[1]), f64::from(pos[2]));
    let found = game.native_item_entities(&dim, [x, y - 2.0, z], [x + 1.0, y, z + 1.0]);
    found.iter().find(|e| pressing(&e.stack.item).is_some()).map(|e| (e.stack.item.to_string(), 2, false))
}

fn press_now(game: &mut Game<'_>, pos: [i32; 3], nbt: &mut Compound) {
    // the head hits: the belt sound on a belt, the heavy one otherwise (also on an empty strike); the window game
    // shows the item particles from the counter "ph" and the item "pi" (client_fx)
    let target = press_target(game, pos);
    match &target {
        Some((_, _, true)) => sfx(game, "create:mechanical_press_activation_belt", pos, 0.6, 1.0),
        _ => sfx(game, "create:mechanical_press_activation", pos, 0.5, 1.0),
    }
    if let Some((item, depth, _)) = target {
        let strikes = get_int(nbt, "ph", 0).wrapping_add(1);
        put_int(nbt, "ph", strikes);
        put_int(nbt, "pd", depth);
        put_text(nbt, "pi", &item);
    }
    for below in [1, 2] {
        if press_one(game, [pos[0], pos[1] - below, pos[2]]) {
            return;
        }
    }
    let dim = game.dim.id().to_string();
    let (x, y, z) = (f64::from(pos[0]), f64::from(pos[1]), f64::from(pos[2]));
    let found = game.native_item_entities(&dim, [x, y - 2.0, z], [x + 1.0, y, z + 1.0]);
    for e in found {
        let Some(result) = pressing(&e.stack.item) else { continue };
        let mut rest = e.stack.clone();
        rest.count = e.stack.count.saturating_sub(1);
        if game.native_set_item_entity(&dim, e.id, rest) {
            game.spawn_item(stack_of(result, 1), e.position, [0.0, 0.1, 0.0], 10);
            return;
        }
    }
}

// One tick of the press: a cycle (head down, head up) runs only while there is something to press,
// at the pace of the shaft. The phase (degrees, 0 = head up, 180 = at the bottom) is kept in the
// block entity and sent to the clients that draw the head. True when it changed.
fn press_tick(game: &mut Game<'_>, pos: [i32; 3], nbt: &mut Compound, speed: f32) -> bool {
    if game.serving.is_none() && game.options.dedicated.is_none() {
        return false;
    }
    let rpm = speed.abs();
    let phase = get_f32(nbt, "pp");
    if rpm < 1.0 {
        return false;
    }
    if phase == 0.0 {
        let dim = game.dim.id().to_string();
        let signal = game.native_neighbor_signal(&dim, pos) > 0;
        if !signal && !pressable_below(game, pos) {
            return false;
        }
    }
    // The pace of Create: a cycle is 240 units, and each tick adds 1 to 60 units (rpm / 512 of the way),
    // so about 8 ticks per stroke at 256 rpm, 60 at 32 rpm and 240 at 8 rpm. 1.5 degrees per unit.
    let units = (1.0 + (rpm / 512.0).clamp(0.0, 1.0) * 59.0).floor();
    let mut next = phase + units * 1.5;
    if phase < 180.0 && next >= 180.0 {
        press_now(game, pos, nbt);
    }
    if next >= 360.0 {
        next = 0.0;
    }
    put_f32(nbt, "pp", next);
    true
}

// Create draws a stack lying on a belt, depot or saw as several copies: one for a single item, then one
// more for each doubling, up to five. Copy k sits a little apart from the first.
// Slots holding the same item are joined, up to 64 in each.
fn merge_same(list: &mut Vec<(String, u32)>) {
    let mut out: Vec<(String, u32)> = Vec::new();
    for (item, count) in list.drain(..) {
        let mut left = count;
        for e in out.iter_mut() {
            if e.0 == item && e.1 < 64 && left > 0 {
                let add = (64 - e.1).min(left);
                e.1 += add;
                left -= add;
            }
        }
        if left > 0 {
            out.push((item, left));
        }
    }
    *list = out;
}

fn stack_copies(count: u32) -> u32 {
    if count <= 1 {
        1
    } else {
        (1 + (31 - count.leading_zeros())).min(5)
    }
}

fn copy_offset(k: u32, is_block: bool) -> [f32; 3] {
    if is_block {
        match k {
            0 => [0.0, 0.0, 0.0],
            1 => [0.11, 0.0, 0.08],
            2 => [-0.11, 0.0, 0.08],
            3 => [0.0, 0.0, -0.12],
            _ => [0.0, 0.12, 0.0],
        }
    } else {
        let sign = if k % 2 == 0 { 1.0 } else { -1.0 };
        [sign * 0.035 * (k as f32), 0.03 * (k as f32), -sign * 0.025 * (k as f32)]
    }
}

// ---- belts ----
// A belt is a row of belt pieces (start, middle..., end) made by the belt connector item between two
// shafts. Turning, it carries the items lying on it along its facing (the other way when the speed
// is negative) and hands the last one over to a free depot straight ahead.

static PENDING: Mutex<Option<[i32; 3]>> = Mutex::new(None);

fn is_air(name: &str) -> bool {
    name == "minecraft:air" || name == "minecraft:cave_air" || name == "minecraft:void_air"
}

const BELT_GAP: f32 = 0.5;
const BELT_MAX: usize = 4;
const BELT_TOP: f32 = 0.83;
// How far an item leans on a sloped belt, in degrees (turn the sign if it leans the wrong way).
const BELT_SLOPE_LEAN: f32 = 45.0;

// How high an item rides on a piece of a sloped belt, as Create's BeltHelper.getVectorForOffset: the first half block
// of the belt and the last are flat and the rise is in between, so the height follows the part of the belt the piece
// is, not only how far along it the item is.
fn belt_slope_y(up: bool, part: &str, p: f32) -> f32 {
    let c = 0.81;
    let rise = match part {
        "start" => (p - 0.5).max(0.0),
        "end" => p.min(0.5) - 0.5,
        _ => p - 0.5,
    };
    // The slope's surface stands 0.3125 from the middle of the block along its normal, which is 0.4419 straight up
    // (the flat belt's 0.3125 is the surface only on the flat): an item on the ramp has to be that much higher or it
    // sinks into the belt. A start or end piece blends in over the part next to the flat.
    let ramp = match part {
        "start" => ((p - 0.5) / 0.2).clamp(0.0, 1.0),
        "end" => ((0.5 - p) / 0.2).clamp(0.0, 1.0),
        _ => 1.0,
    };
    let lift = 0.1295 * ramp;
    if up {
        c + rise + lift
    } else {
        c - rise + lift
    }
}

// An item stack riding a belt piece: where it is along the piece (0 at the back end, 1 at the front end).
#[derive(Clone)]
struct BeltItem {
    item: String,
    count: u32,
    p: f32,
    moving: bool,
    // a fan processing under way on it: its kind (0 none) and the time left
    pt: u8,
    pm: i32,
}

// The piece keeps its items as one text: item|count|where|moving;item|count|where|moving...
fn belt_items(n: &Compound) -> Vec<BeltItem> {
    let text = get_text(n, "bi");
    let mut out = Vec::new();
    for part in text.split(';') {
        let mut f = part.splitn(6, '|');
        let (Some(item), Some(count), Some(p)) = (f.next(), f.next(), f.next()) else { continue };
        let (Ok(count), Ok(p)) = (count.parse::<u32>(), p.parse::<f32>()) else { continue };
        let moving = f.next() == Some("1");
        let pt = f.next().and_then(|v| v.parse::<u8>().ok()).unwrap_or(0);
        let pm = f.next().and_then(|v| v.parse::<i32>().ok()).unwrap_or(0);
        if !item.is_empty() && count > 0 {
            out.push(BeltItem { item: item.to_string(), count, p, moving, pt, pm });
        }
    }
    out
}

fn belt_store(n: &mut Compound, items: &[BeltItem]) {
    let mut text = String::new();
    for (i, b) in items.iter().enumerate() {
        if i > 0 {
            text.push(';');
        }
        text.push_str(&b.item);
        text.push('|');
        text.push_str(&b.count.to_string());
        text.push('|');
        text.push_str(&b.p.to_string());
        text.push('|');
        text.push_str(if b.moving { "1" } else { "0" });
        if b.pt != 0 {
            text.push('|');
            text.push_str(&b.pt.to_string());
            text.push('|');
            text.push_str(&b.pm.to_string());
        }
    }
    n.insert(JavaString::from("bi"), Tag::String(JavaString::from(text.as_str())));
}

static BELT_VIEW: Mutex<Vec<([i32; 3], String, f64, Vec<BeltItem>)>> = Mutex::new(Vec::new());

// The drawing side: the picture of the piece as last sent and the time it was first seen, so the items
// can be drawn moving on from where that picture put them, smoothly, whatever the network does.
fn belt_view(pos: [i32; 3], nbt: &Compound, now: f64) -> (Vec<BeltItem>, f64) {
    let text = get_text(nbt, "bi");
    let Ok(mut g) = BELT_VIEW.lock() else { return (belt_items(nbt), now) };
    if let Some(i) = g.iter().position(|e| e.0 == pos) {
        if g[i].1 == text {
            return (g[i].3.clone(), g[i].2);
        }
        let v = belt_items(nbt);
        if v.is_empty() {
            g.remove(i);
            return (v, now);
        }
        g[i] = (pos, text, now, v.clone());
        return (v, now);
    }
    let v = belt_items(nbt);
    if !v.is_empty() {
        g.push((pos, text, now, v.clone()));
    }
    (v, now)
}

fn belt_items_at(game: &mut Game<'_>, p: [i32; 3]) -> Option<Vec<BeltItem>> {
    if game.native_block(p) != "create:belt" {
        return None;
    }
    game.native_with_mod_block_entity(p, |e| belt_items(&e.nbt))
}

// Where on the piece a free spot is for a new item, nearest the middle first.
fn belt_free_spot(items: &[BeltItem]) -> Option<f32> {
    if items.len() >= BELT_MAX {
        return None;
    }
    [0.5, 0.25, 0.75, 0.05, 0.95]
        .iter()
        .copied()
        .find(|c| items.iter().all(|b| (b.p - *c).abs() >= BELT_GAP))
}

// Hands an item that reached the end of the piece to what lies ahead: the next piece, a free depot, or the air.
// `over` is how far past the end of the piece the item has already moved this tick: the next piece takes it that far in,
// so the item keeps its speed over the joint.
fn belt_hand_over(game: &mut Game<'_>, pos: [i32; 3], me: &Node, sign: f32, item: &BeltItem, over: f32, belt_speed: f32) -> bool {
    let along = me.along();
    let dirn = if sign > 0.0 { 1 } else { -1 };
    let next = [pos[0] + along[0] * dirn, pos[1] + along[1] * dirn, pos[2] + along[2] * dirn];
    if let Some(n) = node_at(game, next) {
        if n.kind == Kind::Belt && n.front == me.front && (n.slope == 3) == (me.slope == 3) {
            let entry = if sign > 0.0 { 0.0 } else { 1.0 };
            let start = (entry + sign * over.clamp(0.0, 0.4)).clamp(0.0, 1.0);
            let carried = item.clone();
            let ok = game
                .native_with_mod_block_entity(next, move |e| {
                    let mut v = belt_items(&e.nbt);
                    if v.len() >= BELT_MAX || v.iter().any(|b| (b.p - entry).abs() < BELT_GAP) {
                        return false;
                    }
                    v.push(BeltItem { p: start, moving: true, ..carried });
                    belt_store(&mut e.nbt, &v);
                    true
                })
                .unwrap_or(false);
            if ok {
                game.native_block_entity_sync(next);
            }
            return ok;
        }
    }
    if crusher_accept(game, next, item) {
        return true;
    }
    if let Some(n) = node_at(game, next) {
        if n.kind == Kind::Saw && n.front == [0, 1, 0] && saw_accept(game, next, item) {
            return true;
        }
    }
    match depot_at(game, next) {
        Some(None) => {
            depot_set(game, next, Some((item.item.clone(), item.count)));
            return true;
        }
        Some(Some(_)) => return false,
        None => {}
    }
    // A basin ahead takes the stack as ingredients when all of it fits.
    if game.native_block(next) == BASIN_BLOCK {
        let name = item.item.clone();
        let count = item.count;
        let fits = game
            .native_with_mod_block_entity(next, move |e| {
                let mut inb = bag_read(&e.nbt, "in");
                bag_add(&mut inb, &name, count) == count
            })
            .unwrap_or(false);
        return fits && storage_give(game, next, &item.item, item.count) == item.count;
    }
    // Anything else solid ahead holds the stack at the end of the piece. Only the open air lets it
    // fall off, otherwise it would land back on the belt and be taken up again, a pop back.
    if !is_air(&game.native_block(next)) {
        return false;
    }
    let s = f64::from(sign);
    let edge = [
        f64::from(pos[0]) + 0.5 + f64::from(along[0]) * s * 0.6,
        f64::from(pos[1]) + 0.9 + f64::from(along[1]) * s * 0.6,
        f64::from(pos[2]) + 0.5 + f64::from(along[2]) * s * 0.6,
    ];
    // launched with the belt's own speed (blocks per tick), a little more the faster it runs
    let r = f64::from(belt_speed.abs() / 256.0).min(1.5);
    let v = 0.02 + r * 0.9;
    let lift = 0.04 + r * 0.16;
    let push = [f64::from(along[0]) * s * v, lift + f64::from(along[1]) * s * v, f64::from(along[2]) * s * v];
    if item.count == 1 && game.native_block(next) == DRAIN {
        if bucket_fluid(&item.item).is_some() && drain_accept(game, next, &item.item) {
            return true;
        }
    }
    game.spawn_item(stack_of(&item.item, item.count), edge, push, 20);
    true
}

// One tick of a belt piece: items lying on it are taken in, the ones it carries move on at the speed of
// the belt (a gap apart) and pass to the next piece, a free depot, or fall off the end. True when it changed.
// Which way a belt carries things for a positive speed, along its facing: the top of a roller that turns
// counterclockwise about its shaft (as the shafts of the belt turn) runs along shaft x up, which is
// +z, and along z x up, which is -x. 1.0 is with the facing, -1.0 against it.
// The same for a belt piece of any slope. A vertical belt carries up when it faces east or north.
fn belt_flip_of(me: &Node) -> f32 {
    if me.slope == 3 {
        (me.front[0] - me.front[2]) as f32
    } else {
        belt_flip(me.front)
    }
}

fn belt_flip(front: [i32; 3]) -> f32 {
    if front[0] != 0 {
        -(front[0] as f32)
    } else {
        front[2] as f32
    }
}

// A running press stands one or two blocks above this belt piece.
fn press_above_running(game: &mut Game<'_>, pos: [i32; 3]) -> bool {
    for up in [1, 2] {
        let p = [pos[0], pos[1] + up, pos[2]];
        if game.native_block(p) == "create:mechanical_press" {
            let r = game.native_with_mod_block_entity(p, |e| get_f32(&e.nbt, "speed"));
            if r.map_or(false, |sp| sp.abs() >= 1.0) {
                return true;
            }
        }
    }
    false
}

fn belt_tick(game: &mut Game<'_>, pos: [i32; 3], nbt: &mut Compound, me: &Node, speed: f32) -> bool {
    if game.serving.is_none() && game.options.dedicated.is_none() {
        return false;
    }
    let mut items = belt_items(nbt);
    let before = items.len();
    let mut changed = false;
    let line = axis_of(me.front);
    let dim = game.dim.id().to_string();
    let here = [f64::from(pos[0]), f64::from(pos[1]), f64::from(pos[2])];
    if items.len() < BELT_MAX {
        // a vertical belt takes loose items from the block and from the side it faces
        let (lo, hi) = if me.slope == 3 {
            let mut lo = [here[0], here[1], here[2]];
            let mut hi = [here[0] + 1.0, here[1] + 1.0, here[2] + 1.0];
            if me.front[line] > 0 {
                hi[line] += 0.7;
            } else {
                lo[line] -= 0.7;
            }
            (lo, hi)
        } else {
            // a little wider than the piece, so an item on its edge is not missed (and does not fall off it)
            ([here[0] - 0.3, here[1] + 0.5, here[2] - 0.3], [here[0] + 1.3, here[1] + 1.9, here[2] + 1.3])
        };
        let found = game.native_item_entities(&dim, lo, hi);
        for e in found {
            if items.len() >= BELT_MAX {
                break;
            }
            if e.stack.count == 0 {
                continue;
            }
            // an item over the next cell belongs to what is there: another belt takes it for itself, and only an
            // item hanging over an edge with no belt under it is taken here
            let cell = [e.position[0].floor() as i32, pos[1], e.position[2].floor() as i32];
            if (cell[0] != pos[0] || cell[2] != pos[2]) && game.native_block(cell) == "create:belt" {
                continue;
            }
            let along = (e.position[line] - here[line]) as f32;
            // what lies past an end belongs to what is there (or falls): without this an item the belt has just let
            // fall off its end was taken straight back
            if me.slope != 3 && !(-0.02..=1.02).contains(&along) {
                continue;
            }
            let p = if me.slope == 3 {
                ((e.position[1] - here[1]) as f32).clamp(0.0, 1.0)
            } else if me.front[line] > 0 {
                along
            } else {
                1.0 - along
            };
            let Some(spot) = belt_free_spot(&items) else { break };
            let spot = if items.iter().all(|b| (b.p - p).abs() >= BELT_GAP) { p.clamp(0.0, 1.0) } else { spot };
            let mut gone = e.stack.clone();
            gone.count = 0;
            if game.native_set_item_entity(&dim, e.id, gone) {
                items.push(BeltItem { item: e.stack.item.to_string(), count: e.stack.count, p: spot, moving: false, pt: 0, pm: 0 });
                changed = true;
            }
        }
    }
    if speed.abs() >= 1.0 && !items.is_empty() {
        let sign = (if speed > 0.0 { 1.0f32 } else { -1.0 }) * belt_flip_of(me);
        let step = speed.abs() / 480.0 * sign;
        items.sort_by(|a, b| (b.p * sign).partial_cmp(&(a.p * sign)).unwrap_or(std::cmp::Ordering::Equal));
        let mut ahead: Option<f32> = None;
        let mut kept: Vec<BeltItem> = Vec::new();
        // Under a running press a pressable stack waits in the middle of the piece until it is pressed.
        let hold = items.iter().any(|b| pressing(&b.item).is_some()) && press_above_running(game, pos);
        // A crushable stack waits in the middle of a piece that runs between two working wheels until they take it.
        let crush_hold = me.slope == 0
            && items.iter().any(|b| recipe_for(game, "create:crushing", &b.item).is_some())
            && crusher_gap_of_belt(game, pos).is_some();
        // While the wheels are busy a crushable stack waits at the end of the piece before the one in the gap, on
        // the belt, and not inside the wheels.
        let pre_crush = if me.slope == 0 && items.iter().any(|b| recipe_for(game, "create:crushing", &b.item).is_some()) {
            let a = me.along();
            let d = if sign > 0.0 { 1 } else { -1 };
            let ahead_pos = [pos[0] + a[0] * d, pos[1] + a[1] * d, pos[2] + a[2] * d];
            match crusher_gap_of_belt(game, ahead_pos) {
                Some(g) => crusher_busy(game, g),
                None => false,
            }
        } else {
            false
        };
        let tunnel_at = [pos[0], pos[1] + 1, pos[2]];
        let tunnel_block = game.native_block(tunnel_at);
        let tunnel = me.slope == 0 && tunnel_name(&tunnel_block);
        let brass = me.slope == 0 && tunnel_block == "create:brass_tunnel";
        let mut flaps: Vec<(usize, bool)> = Vec::new();
        for mut b in items {
            let mut np = b.p + step;
            if let Some(a) = ahead {
                let limit = a - BELT_GAP * sign;
                if sign > 0.0 && np > limit {
                    np = limit.max(b.p);
                }
                if sign < 0.0 && np < limit {
                    np = limit.min(b.p);
                }
            }
            if (hold && pressing(&b.item).is_some()) || (crush_hold && recipe_for(game, "create:crushing", &b.item).is_some()) {
                if sign > 0.0 && b.p <= 0.5 {
                    np = np.min(0.5);
                } else if sign < 0.0 && b.p >= 0.5 {
                    np = np.max(0.5);
                }
            }
            if pre_crush && recipe_for(game, "create:crushing", &b.item).is_some() {
                if sign > 0.0 && b.p <= 0.95 {
                    np = np.min(0.95);
                } else if sign < 0.0 && b.p >= 0.05 {
                    np = np.max(0.05);
                }
            }
            let near = if sign > 0.0 { b.p <= 0.5 } else { b.p >= 0.5 };
            if near && spout_holds(game, pos, &b.item) {
                np = if sign > 0.0 { np.min(0.5) } else { np.max(0.5) };
            }
            if near && deployer_holds(game, pos, &b.item) {
                np = if sign > 0.0 { np.min(0.5) } else { np.max(0.5) };
            }
            if brass && np != b.p {
                let mid = |p: f32| (if me.front[line] > 0 { p } else { 1.0 - p }) < 0.5;
                if mid(b.p) != mid(np) {
                    match tunnel_route(game, tunnel_at, pos, &b, (np > b.p) == (me.front[line] > 0)) {
                        Route::Gone => {
                            changed = true;
                            continue;
                        }
                        Route::Pass(c) => {
                            if c != b.count {
                                b.count = c;
                                changed = true;
                            }
                        }
                        Route::Hold(c) => {
                            if c != b.count {
                                b.count = c;
                                changed = true;
                            }
                            np = b.p;
                        }
                    }
                }
            }
            if tunnel && np != b.p {
                // positions along the world line, 0 at the low end of the piece
                let w = |p: f32| if me.front[line] > 0 { p } else { 1.0 - p };
                let (w0, w1) = (w(b.p), w(np));
                for (end, at) in [(0usize, 0.15f32), (1usize, 0.85f32)] {
                    if (w0 < at) != (w1 < at) {
                        // moving up the line passes the low flap going in and the high flap going out
                        let up = w1 > w0;
                        flaps.push((end, up == (end == 0)));
                    }
                }
            }
            let exited = if sign > 0.0 { np >= 1.0 } else { np <= 0.0 };
            if exited {
                let over = if sign > 0.0 { np - 1.0 } else { -np };
                if belt_hand_over(game, pos, me, sign, &b, over, speed) {
                    changed = true;
                    continue;
                }
                np = if sign > 0.0 { 0.999 } else { 0.001 };
            }
            // Only starting or stopping needs a fresh picture on the clients; they carry the item on
            // themselves while it moves.
            let mv = (np - b.p).abs() > 1e-6;
            if mv != b.moving {
                b.moving = mv;
                changed = true;
            }
            b.p = np;
            ahead = Some(np);
            kept.push(b);
        }
        items = kept;
        for (end, inward) in flaps {
            tunnel_flap(game, tunnel_at, end, inward);
        }
    } else {
        for b in items.iter_mut() {
            if b.moving {
                b.moving = false;
                changed = true;
            }
        }
    }
    belt_store(nbt, &items);
    changed || items.len() != before
}

const DYES: [&str; 16] = [
    "black", "blue", "brown", "cyan", "gray", "green", "light_blue", "light_gray", "lime", "magenta", "orange", "pink", "purple", "red", "white", "yellow",
];

// The colour of a dye item, as a belt takes it.
fn dye_color(item: &str) -> Option<&'static str> {
    let name = item.strip_prefix("minecraft:")?.strip_suffix("_dye")?;
    DYES.iter().copied().find(|c| *c == name)
}

// Every piece of the belt through `at`.
fn belt_chain(game: &mut Game<'_>, at: [i32; 3]) -> Vec<[i32; 3]> {
    let Some(me) = node_at(game, at) else { return Vec::new() };
    if me.kind != Kind::Belt {
        return Vec::new();
    }
    let along = me.along();
    let mut pieces = vec![at];
    for sgn in [-1, 1] {
        let mut p = at;
        for _ in 0..40 {
            p = [p[0] + along[0] * sgn, p[1] + along[1] * sgn, p[2] + along[2] * sgn];
            match node_at(game, p) {
                Some(n) if n.kind == Kind::Belt && n.front == me.front && n.slope == me.slope => pieces.push(p),
                _ => break,
            }
        }
    }
    pieces
}

// A dye on a belt colours the whole belt.
fn belt_dye(game: &mut Game<'_>, pos: [i32; 3], color: &'static str) -> bool {
    let same = game.native_with_mod_block_entity(pos, |e| get_text(&e.nbt, "bc") == color).unwrap_or(true);
    if same {
        return false;
    }
    for p in belt_chain(game, pos) {
        let _ = game.native_with_mod_block_entity(p, move |e| {
            e.nbt.insert(JavaString::from("bc"), Tag::String(JavaString::from(color)));
        });
        game.native_block_entity_sync(p);
    }
    sfx(game, "minecraft:item.dye.use", pos, 0.8, 1.0);
    true
}

// A casing on a belt piece covers it; a wrench takes the cover off again.
// The cover of a belt piece lives in its block state, so it shows as soon as the block does.
fn belt_cover_of(game: &mut Game<'_>, pos: [i32; 3]) -> String {
    let c = game.native_block_property(pos, "cover").map(|v| v.to_string()).unwrap_or_default();
    if c == "none" {
        String::new()
    } else {
        c
    }
}

fn belt_cover_click(game: &mut Game<'_>, pos: [i32; 3], held: &str) -> bool {
    let kind = match held {
        "create:andesite_casing" => "andesite",
        "create:brass_casing" => "brass",
        _ => return false,
    };
    let had = belt_cover_of(game, pos);
    if had == kind {
        return false;
    }
    game.native_set_block_property(pos, "cover", kind);
    if !had.is_empty() {
        let at = [f64::from(pos[0]) + 0.5, f64::from(pos[1]) + 1.0, f64::from(pos[2]) + 0.5];
        game.spawn_item(stack_of(&format!("create:{}_casing", had), 1), at, [0.0, 0.1, 0.0], 10);
    }
    sfx(game, "minecraft:block.stone.place", pos, 0.8, 1.0);
    true
}

fn belt_uncover(game: &mut Game<'_>, pos: [i32; 3]) -> bool {
    let had = belt_cover_of(game, pos);
    if had.is_empty() {
        return false;
    }
    game.native_set_block_property(pos, "cover", "none");
    let at = [f64::from(pos[0]) + 0.5, f64::from(pos[1]) + 1.0, f64::from(pos[2]) + 0.5];
    game.spawn_item(stack_of(&format!("create:{}_casing", had), 1), at, [0.0, 0.1, 0.0], 10);
    sfx(game, "minecraft:block.stone.break", pos, 0.8, 1.2);
    true
}

// A broken or taken-apart piece drops what it carried.
fn belt_spill(game: &mut Game<'_>, p: [i32; 3]) {
    let Some(items) = belt_items_at(game, p) else { return };
    let at = [f64::from(p[0]) + 0.5, f64::from(p[1]) + 0.9, f64::from(p[2]) + 0.5];
    for b in items {
        game.spawn_item(stack_of(&b.item, b.count), at, [0.0, 0.1, 0.0], 10);
    }
    let cover = belt_cover_of(game, p);
    if !cover.is_empty() {
        game.spawn_item(stack_of(&format!("create:{}_casing", cover), 1), at, [0.0, 0.1, 0.0], 10);
    }
    let _ = game.native_with_mod_block_entity(p, |e| {
        e.nbt.remove(&JavaString::from("bi"));
        e.nbt.remove(&JavaString::from("bv"));
    });
}

fn say(game: &mut Game<'_>, text: &str) {
    game.native_chat(text);
}

// Takes the belt through `at` apart: the end pieces turn back into shafts, the middle ones vanish, and a
// belt connector drops. `skip` is a piece that is being broken anyway.
fn belt_dismantle(game: &mut Game<'_>, at: [i32; 3], skip: Option<[i32; 3]>) {
    let Some(me) = node_at(game, at) else { return };
    if me.kind != Kind::Belt {
        return;
    }
    let line = axis_of(me.front);
    let along = me.along();
    let mut pieces: Vec<[i32; 3]> = vec![at];
    for sgn in [-1, 1] {
        let mut p = at;
        for _ in 0..40 {
            p = [p[0] + along[0] * sgn, p[1] + along[1] * sgn, p[2] + along[2] * sgn];
            match node_at(game, p) {
                Some(n) if n.kind == Kind::Belt && n.front == me.front && n.slope == me.slope => pieces.push(p),
                _ => break,
            }
        }
    }
    let shaft_axis = if line == 0 { 2 } else { 0 };
    let dim = game.dim.id().to_string();
    let shaft = game.pack.assets.registry.default_state("create:shaft");
    for p in pieces {
        if Some(p) == skip {
            continue;
        }
        belt_spill(game, p);
        let part = game.native_block_property(p, "part").map(|v| v.to_string()).unwrap_or_default();
        if part != "middle" {
            if let Some(base) = shaft {
                game.native_set_block(&dim, p, base, 3);
                game.native_set_block_property(p, "axis", axis_char(shaft_axis));
            }
        } else {
            game.native_set_block(&dim, p, BlockStateId(0), 3);
        }
    }
    let drop = [f64::from(at[0]) + 0.5, f64::from(at[1]) + 1.0, f64::from(at[2]) + 0.5];
    game.spawn_item(stack_of("create:belt_connector", 1), drop, [0.0, 0.1, 0.0], 10);
}

// A belt piece checks its neighbours now and then: a start needs a piece ahead, an end one behind, a middle
// both. If one is gone the belt comes apart.
fn belt_validate(game: &mut Game<'_>, pos: [i32; 3], me: &Node) {
    if game.serving.is_none() && game.options.dedicated.is_none() {
        return;
    }
    let part = game.native_block_property(pos, "part").map(|v| v.to_string()).unwrap_or_default();
    let line = axis_of(me.front);
    let need_ahead = part != "end";
    let need_behind = part != "start";
    let mut broken = false;
    for (need, sgn) in [(need_ahead, 1), (need_behind, -1)] {
        if !need {
            continue;
        }
        let along = me.along();
        let p = [pos[0] + along[0] * sgn, pos[1] + along[1] * sgn, pos[2] + along[2] * sgn];
        let ok = matches!(node_at(game, p), Some(n) if n.kind == Kind::Belt && n.front == me.front && n.slope == me.slope);
        if !ok {
            broken = true;
        }
    }
    if broken {
        belt_dismantle(game, pos, None);
    }
}

// The belt connector: click one shaft, then another shaft on the same axis in a straight horizontal
// line across it (up to 20 apart). The shafts become the pulleys and belt pieces fill the gap. A belt
// can also be made longer: click one of its end pieces, then a new shaft further along the same line
// (beyond the end), and the belt grows to the new shaft.

// The axis the shaft (or the end of a belt) turns about, and whether it is the end piece of a belt.
fn connector_axis(game: &Game<'_>, p: [i32; 3]) -> Option<(usize, bool)> {
    let name = game.native_block(p);
    if name == "create:shaft" {
        let a = game.native_block_property(p, "axis").and_then(|v| parse_axis(&v))?;
        if a == 1 {
            return None;
        }
        return Some((a, false));
    }
    if name == "create:belt" {
        let part = game.native_block_property(p, "part").map(|v| v.to_string()).unwrap_or_default();
        let slope = game.native_block_property(p, "slope").map(|v| v.to_string()).unwrap_or_default();
        if part == "middle" || slope != "horizontal" {
            return None;
        }
        let front = parse_dir(&game.native_block_property(p, "facing")?)?;
        let line = axis_of(front);
        return Some((if line == 0 { 2 } else { 0 }, true));
    }
    None
}

fn belt_piece(game: &mut Game<'_>, base: BlockStateId, p: [i32; 3], facing: &str, part: &str) {
    belt_piece_s(game, base, p, facing, part, "horizontal");
}

// The outline and the collision of a belt come from the hidden property "shp" (the data file lists the boxes of each
// value, taken from Create's BeltShapes): it follows facing, part and slope, and is kept right by belt_shape_fix.
fn belt_shp(facing: &str, part: &str, slope: &str) -> String {
    let axis = if facing == "east" || facing == "west" { "x" } else { "z" };
    let kind = match slope {
        "vertical" => 'v',
        "horizontal" => 'f',
        "sideways" => 's',
        "upward" => 'a',
        _ => 'd',
    };
    let full = part == "middle" || part == "pulley";
    if full && matches!(kind, 'v' | 'f' | 's') {
        return format!("{}_full_{}", kind, axis);
    }
    let which = if full { "full" } else if part == "start" { "start" } else { "end" };
    format!("{}_{}_{}", kind, which, facing)
}

fn belt_shape_fix(game: &mut Game<'_>, pos: [i32; 3]) {
    let get = |g: &Game<'_>, k: &str| g.native_block_property(pos, k).map(|v| v.to_string()).unwrap_or_default();
    let have = get(game, "shp");
    if have.is_empty() {
        return;
    }
    let want = belt_shp(&get(game, "facing"), &get(game, "part"), &get(game, "slope"));
    if have != want {
        game.native_set_block_property(pos, "shp", &want);
    }
}

fn belt_piece_s(game: &mut Game<'_>, base: BlockStateId, p: [i32; 3], facing: &str, part: &str, slope: &str) {
    let dim = game.dim.id().to_string();
    game.native_set_block(&dim, p, base, 3);
    game.native_set_block_property(p, "facing", facing);
    game.native_set_block_property(p, "part", part);
    game.native_set_block_property(p, "slope", slope);
    game.native_set_block_property(p, "casing", "false");
    belt_shape_fix(game, p);
}

// A belt between two shafts that are not level: rising or falling one block for each block across (45 degrees),
// or straight up (the two shafts one above the other). The first shaft is the start of a sloped belt; a vertical
// belt starts at the lower shaft and faces the side that was clicked.
fn belt_slanted(game: &mut Game<'_>, a: [i32; 3], b: [i32; 3], axis: usize, delta: [i32; 3]) {
    let h = if axis == 0 { 2 } else { 0 };
    let steps = delta[1].abs();
    let Some(base) = game.pack.assets.registry.default_state("create:belt") else { return };
    let vertical = delta[h] == 0;
    let mut front = [0; 3];
    let origin;
    let step;
    let slope;
    if vertical {
        origin = if a[1] < b[1] { a } else { b };
        let side = click_face(game, b).map(|f| f[h]).filter(|v| *v != 0).unwrap_or(1);
        front[h] = side;
        step = [0, 1, 0];
        slope = "vertical";
    } else {
        origin = a;
        front[h] = delta[h].signum();
        step = [front[0], delta[1].signum(), front[2]];
        slope = if delta[1] > 0 { "upward" } else { "downward" };
    }
    for i in 1..steps {
        let p = [origin[0] + step[0] * i, origin[1] + step[1] * i, origin[2] + step[2] * i];
        if !is_air(&game.native_block(p)) {
            say(game, "Belt connector: something is in the way");
            return;
        }
    }
    let facing = dir_name(front);
    for i in 0..=steps {
        let p = [origin[0] + step[0] * i, origin[1] + step[1] * i, origin[2] + step[2] * i];
        let part = if i == 0 {
            "start"
        } else if i == steps {
            "end"
        } else {
            "middle"
        };
        belt_piece_s(game, base, p, facing, part, slope);
    }
    if !game.creative {
        game.consume_held();
    }
    say(game, if vertical { "Belt connector: vertical belt made" } else { "Belt connector: sloped belt made" });
}

// A click with the connector on the start or end piece of a flat belt makes the belt one piece longer: the
// piece becomes a middle one and the pulley moves out to a new end. True when the block was a belt.
fn belt_extend(game: &mut Game<'_>, pos: [i32; 3]) -> bool {
    if game.native_block(pos) != "create:belt" {
        return false;
    }
    let part = game.native_block_property(pos, "part").map(|v| v.to_string()).unwrap_or_default();
    let slope = game.native_block_property(pos, "slope").map(|v| v.to_string()).unwrap_or_default();
    if (part != "start" && part != "end") || slope != "horizontal" {
        say(game, "Belt connector: click the end of a flat belt to make it longer");
        return true;
    }
    let Some(front) = game.native_block_property(pos, "facing").and_then(|v| parse_dir(&v)) else { return true };
    let ext = if part == "end" { front } else { neg(front) };
    let np = [pos[0] + ext[0], pos[1], pos[2] + ext[2]];
    if !is_air(&game.native_block(np)) {
        say(game, "Belt connector: something is in the way");
        return true;
    }
    let line = axis_of(front);
    let mut count = 1;
    for sgn in [-1, 1] {
        let mut q = pos;
        for _ in 0..40 {
            q[line] += sgn;
            match node_at(game, q) {
                Some(n) if n.kind == Kind::Belt && n.front == front => count += 1,
                _ => break,
            }
        }
    }
    if count >= 20 {
        say(game, "Belt connector: the belt cannot be longer");
        return true;
    }
    let Some(base) = game.pack.assets.registry.default_state("create:belt") else { return true };
    let facing = dir_name(front);
    game.native_set_block_property(pos, "part", "middle");
    belt_piece(game, base, np, facing, &part);
    if !game.creative {
        game.consume_held();
    }
    say(game, "Belt connector: belt made longer");
    true
}

// A shaft pushed into the middle of a belt turns that piece into a pulley, so power can come in anywhere.
fn belt_add_pulley(game: &mut Game<'_>, pos: [i32; 3]) {
    let part = game.native_block_property(pos, "part").map(|v| v.to_string()).unwrap_or_default();
    if part != "middle" {
        say(game, "A shaft goes into the middle of a belt");
        return;
    }
    game.native_set_block_property(pos, "part", "pulley");
    if !game.creative {
        game.consume_held();
    }
    say(game, "Shaft put into the belt");
}

fn belt_connector(game: &mut Game<'_>, pos: [i32; 3]) {
    if belt_extend(game, pos) {
        return;
    }
    let Some((axis, end_here)) = connector_axis(game, pos) else {
        say(game, "Belt connector: click a horizontal shaft or the end of a belt");
        return;
    };
    let first = match PENDING.lock() {
        Ok(mut p) => p.take(),
        Err(_) => None,
    };
    let Some(a) = first else {
        if let Ok(mut p) = PENDING.lock() {
            *p = Some(pos);
        }
        say(game, "Belt connector: now click the other shaft");
        return;
    };
    if a == pos {
        say(game, "Belt connector: cancelled");
        return;
    }
    let Some((axis_a, end_a)) = connector_axis(game, a) else {
        say(game, "Belt connector: the first block changed, start again");
        return;
    };
    if end_a && end_here {
        say(game, "Belt connector: join the end of a belt to a shaft");
        return;
    }
    let h = if axis == 0 { 2 } else { 0 };
    let delta = [pos[0] - a[0], pos[1] - a[1], pos[2] - a[2]];
    let len = delta[h].abs();
    if axis_a == axis && !end_a && !end_here && delta[axis] == 0 && delta[1] != 0 && delta[1].abs() <= 19 && (len == 0 || len == delta[1].abs()) {
        belt_slanted(game, a, pos, axis, delta);
        return;
    }
    if axis_a != axis || delta[1] != 0 || delta[axis] != 0 || len < 1 || len > 19 {
        say(game, "Belt connector: the shafts must share an axis and line up across it, up to 20 apart");
        return;
    }
    let mut d = [0; 3];
    d[h] = delta[h].signum();
    let Some(base) = game.pack.assets.registry.default_state("create:belt") else { return };
    if end_a || end_here {
        // extending a belt: from its end piece to a new shaft further along the same line
        let (piece, shaft, dir) = if end_a { (a, pos, d) } else { (pos, a, neg(d)) };
        let Some(front) = game.native_block_property(piece, "facing").and_then(|v| parse_dir(&v)) else { return };
        let part = game.native_block_property(piece, "part").map(|v| v.to_string()).unwrap_or_default();
        let ahead = if part == "end" { front } else { neg(front) };
        // `dir` points from the piece to the shaft
        let to_shaft = if end_a { d } else { neg(d) };
        let _ = dir;
        if to_shaft != ahead {
            say(game, "Belt connector: the new shaft must lie beyond the end of the belt, in line with it");
            return;
        }
        for i in 1..len {
            let p = [piece[0] + to_shaft[0] * i, piece[1], piece[2] + to_shaft[2] * i];
            if !is_air(&game.native_block(p)) {
                say(game, "Belt connector: something is in the way");
                return;
            }
        }
        let facing = dir_name(front);
        game.native_set_block_property(piece, "part", "middle");
        for i in 1..len {
            let p = [piece[0] + to_shaft[0] * i, piece[1], piece[2] + to_shaft[2] * i];
            belt_piece(game, base, p, facing, "middle");
        }
        belt_piece(game, base, shaft, facing, if part == "end" { "end" } else { "start" });
        if !game.creative {
            game.consume_held();
        }
        say(game, "Belt connector: belt extended");
        return;
    }
    for i in 1..len {
        let p = [a[0] + d[0] * i, a[1], a[2] + d[2] * i];
        if !is_air(&game.native_block(p)) {
            say(game, "Belt connector: something is in the way");
            return;
        }
    }
    let facing = dir_name(d);
    for i in 0..=len {
        let p = [a[0] + d[0] * i, a[1], a[2] + d[2] * i];
        let part = if i == 0 {
            "start"
        } else if i == len {
            "end"
        } else {
            "middle"
        };
        belt_piece(game, base, p, facing, part);
    }
    if !game.creative {
        game.consume_held();
    }
    say(game, "Belt connector: belt made");
}

// ---- the mechanical drill ----
// As in Create: a spinning drill works on the block in front of it. Each stage takes
// hardness / (rpm / 100) ticks (at least one), ten stages break the block, and the crack
// shows on it meanwhile. The block drops what its loot table gives, as without a tool.

fn drill_id(pos: [i32; 3]) -> i32 {
    let h = pos[0].wrapping_mul(73856093) ^ pos[1].wrapping_mul(19349663) ^ pos[2].wrapping_mul(83492791);
    0x4000_0000 | (h & 0x3fff_ffff)
}

fn drill_idle(game: &mut Game<'_>, pos: [i32; 3], nbt: &mut Compound) {
    if get_int(nbt, "bp", 0) > 0 {
        // the crack the window game shows is gone with it
        game.native_block_entity_sync(pos);
    }
    put_int(nbt, "bp", 0);
    put_int(nbt, "bt", 0);
    game.destroy_block_progress(drill_id(pos), pos, -1);
}

fn drill_tick(game: &mut Game<'_>, pos: [i32; 3], nbt: &mut Compound, me: &Node, speed: f32) {
    if game.serving.is_none() && game.options.dedicated.is_none() {
        return;
    }
    if speed.abs() < 1.0 {
        drill_idle(game, pos, nbt);
        return;
    }
    let target = [pos[0] + me.front[0], pos[1] + me.front[1], pos[2] + me.front[2]];
    let state = game.world.block(target[0], target[1], target[2]);
    let facts = game.res.facts().get(state).clone();
    let name = facts.name.to_string();
    let empty = name == "minecraft:air"
        || name == "minecraft:cave_air"
        || name == "minecraft:void_air"
        || name == "minecraft:water"
        || name == "minecraft:lava";
    if empty || facts.hardness < 0.0 {
        drill_idle(game, pos, nbt);
        return;
    }
    let was = [get_int(nbt, "bx", i32::MIN), get_int(nbt, "by", i32::MIN), get_int(nbt, "bz", i32::MIN)];
    if was != target {
        say(game, &("Drill: working on ".to_string() + &name));
        put_int(nbt, "bx", target[0]);
        put_int(nbt, "by", target[1]);
        put_int(nbt, "bz", target[2]);
        put_int(nbt, "bp", 0);
        put_int(nbt, "bt", 0);
    }
    let hardness = facts.hardness.max(0.05);
    let break_speed = (speed.abs() / 100.0).clamp(1.0 / 128.0, 16.0);
    let mut wait = get_int(nbt, "bt", 0) - 1;
    let mut progress = get_int(nbt, "bp", 0);
    let mut stepped = false;
    if wait <= 0 {
        let step = ((break_speed / hardness) as i32).clamp(1, (10 - progress).max(1));
        progress += step;
        wait = ((hardness / break_speed) as i32).max(2);
        stepped = true;
    }
    put_int(nbt, "bt", wait);
    put_int(nbt, "bp", progress);
    let id = drill_id(pos);
    // the crack is drawn by the drill itself (as the saw's is), so the new stage goes to the window game
    if stepped {
        game.native_block_entity_sync(pos);
    }
    // each crack stage makes the hit sound of the block (volume 0.25, as Java), the last one the break sound
    if stepped {
        let hit = facts.sounds.hit.to_string();
        block_sfx(game, &hit, target, 0.25, 1.0);
    }
    if progress >= 10 {
        let brk = facts.sounds.break_sound.to_string();
        block_sfx(game, &brk, target, 1.0, 0.8);
        put_int(nbt, "bp", 0);
        put_int(nbt, "bt", 0);
        game.destroy_block_progress(id, target, -1);
        say(game, &("Drill: broke ".to_string() + &name));
        let drops = game.block_loot_at(target, state, None);
        let dim = game.dim.id().to_string();
        if game.native_set_block(&dim, target, BlockStateId(0), 3) {
            game.destroy_particles(target, state);
            for d in drops {
                if &*d.item != "minecraft:air" {
                    game.pop_resource(target, d);
                }
            }
        }
    } else {
        game.destroy_block_progress(id, target, progress.clamp(1, 10) - 1);
    }
}

// ---- fluids: pipes, mechanical pump, valve, tanks and the spout ----
// Pipes hold nothing: they only join things. A running pump walks the pipes on its back and on its
// front (valves that are open let it through) and finds the ends: tanks and spouts (which hold
// fluid) and open pipe ends that touch the world (a water or lava source block there can be drawn
// in, or a source block is placed there). Each step the pump moves a little fluid from the ends at
// its back into itself and on to the ends at its front. Tanks that touch share one pool: the lowest
// tank fills first and the highest empties first.

const FLUID_BE: &str = "create:fluid";
const PIPE: &str = "create:fluid_pipe";
const TANK: &str = "create:fluid_tank";
const SPOUT: &str = "create:spout";
const PUMP: &str = "create:mechanical_pump";
const VALVE: &str = "create:fluid_valve";
const TANK_CAP: i32 = 8000;
const SPOUT_CAP: i32 = 1000;
const BASIN_CAP: i32 = 2000;
const PUMP_CAP: i32 = 2000;
const BUCKET: i32 = 1000;
const DRAIN: &str = "create:item_drain";
const GLASS: &str = "create:glass_fluid_pipe";
const HOSE: &str = "create:hose_pulley";
const HOSE_MAX: f32 = 24.0;
const ROPE: &str = "create:hose_rope_part";
const MAGNET: &str = "create:hose_magnet_part";

// down, up, north, south, west, east: the opposite of index i is i ^ 1.
const DIRS: [[i32; 3]; 6] = [[0, -1, 0], [0, 1, 0], [0, 0, -1], [0, 0, 1], [-1, 0, 0], [1, 0, 0]];

fn add3(a: [i32; 3], b: [i32; 3]) -> [i32; 3] {
    [a[0] + b[0], a[1] + b[1], a[2] + b[2]]
}

// The axis a valve turns on, from the axis of its pipe and its axis_along_first flag.
fn valve_axis(pipe: usize, first: bool) -> usize {
    match pipe {
        0 => {
            if first {
                1
            } else {
                2
            }
        }
        1 => {
            if first {
                0
            } else {
                2
            }
        }
        _ => {
            if first {
                0
            } else {
                1
            }
        }
    }
}

fn fluid_put(n: &mut Compound, fluid: &str, amount: i32) {
    if amount <= 0 || fluid.is_empty() {
        n.remove(&JavaString::from("fl"));
        n.remove(&JavaString::from("fa"));
    } else {
        n.insert(JavaString::from("fl"), Tag::String(JavaString::from(fluid)));
        put_int(n, "fa", amount);
    }
}

fn fluid_bucket(fluid: &str) -> Option<&'static str> {
    match fluid {
        "water" => Some("minecraft:water_bucket"),
        "lava" => Some("minecraft:lava_bucket"),
        "milk" => Some("minecraft:milk_bucket"),
        _ => None,
    }
}

fn bucket_fluid(item: &str) -> Option<&'static str> {
    match item {
        "minecraft:water_bucket" => Some("water"),
        "minecraft:lava_bucket" => Some("lava"),
        "minecraft:milk_bucket" => Some("milk"),
        _ => None,
    }
}

fn fluid_title(fluid: &str) -> &'static str {
    match fluid {
        "water" => "Water",
        "lava" => "Lava",
        "milk" => "Milk",
        _ => "Fluid",
    }
}

fn is_fluid_block(name: &str) -> bool {
    matches!(name, PIPE | TANK | SPOUT | DRAIN | GLASS)
}

// Whether the block at `p` has a fluid port on its face towards `d` (d points from p to the asker).
fn fluid_port(game: &Game<'_>, p: [i32; 3], d: [i32; 3]) -> bool {
    let name = game.native_block(p).to_string();
    match name.as_str() {
        PIPE | TANK => true,
        // the basin has a fluid port on every side and holds fluid (see pool_of)
        BASIN_BLOCK => true,
        // cauldrons have a fluid port on every side (NeoForge gives them the fluid handler)
        "minecraft:cauldron" | "minecraft:water_cauldron" | "minecraft:lava_cauldron" | "minecraft:powder_snow_cauldron" => true,
        SPOUT => d != [0, -1, 0],
        DRAIN => d != [0, 1, 0],
        GLASS => game.native_block_property(p, "axis").and_then(|v| parse_axis(&v.to_string())) == Some(axis_of(d)),
        HOSE => match game.native_block_property(p, "facing").and_then(|v| parse_dir(&v.to_string())) {
            Some(f) => d == neg(cw(f)),
            None => false,
        },
        PUMP | VALVE => match game.native_block_property(p, "facing").and_then(|v| parse_dir(&v.to_string())) {
            Some(f) => axis_of(f) == axis_of(d),
            None => false,
        },
        _ => false,
    }
}

fn pipe_open(game: &Game<'_>, p: [i32; 3], d: [i32; 3]) -> bool {
    game.native_block_property(p, dir_name(d)).map(|v| v == "true").unwrap_or(false)
}

// What Create puts on the side of a pipe that opens towards `d` (getRenderedRimAttachment of the transport
// behaviour and of the pipe): 1 the small joint of a straight run, 2 the connector (towards a bend, a pump or a
// valve), 3 the rim (an open end, a glass pipe, a hose pulley, any other block), 4 the drain (towards a block
// with a fluid port: tank, spout, item drain, basin). A pump whose front faces the pipe gets the connector only.
fn pipe_attachment(game: &Game<'_>, pos: [i32; 3], d: [i32; 3]) -> u8 {
    let q = add3(pos, d);
    let nb = game.native_block(q).to_string();
    let back = neg(d);
    let pump_front = if nb == PUMP { game.native_block_property(q, "facing").and_then(|v| parse_dir(&v.to_string())) } else { None };
    if pump_front == Some(back) {
        return 2;
    }
    let cauldron = matches!(nb.as_str(), "minecraft:cauldron" | "minecraft:water_cauldron" | "minecraft:lava_cauldron" | "minecraft:powder_snow_cauldron");
    if (cauldron || matches!(nb.as_str(), TANK | SPOUT | DRAIN | BASIN_BLOCK)) && fluid_port(game, q, back) {
        return 4;
    }
    if nb == PIPE && pipe_open(game, q, back) {
        let mut axes = [false; 3];
        for e in DIRS.iter() {
            if pipe_open(game, pos, *e) {
                axes[axis_of(*e)] = true;
            }
        }
        return if axes.iter().filter(|a| **a).count() <= 1 { 1 } else { 2 };
    }
    if (nb == PUMP || nb == VALVE) && fluid_port(game, q, back) {
        return 2;
    }
    3
}

// A pipe opens towards every neighbour with a port, and a pipe with a single neighbour also opens on the
// far side (its open end). With no neighbour it keeps the shape it was placed with.
fn pipe_sync(game: &mut Game<'_>, pos: [i32; 3]) {
    let mut open = [false; 6];
    let mut n = 0;
    let mut last = 0;
    for (i, d) in DIRS.iter().enumerate() {
        let q = add3(pos, *d);
        if fluid_port(game, q, neg(*d)) || world_source(game, q).is_some() {
            open[i] = true;
            n += 1;
            last = i;
        }
    }
    if n == 0 {
        return;
    }
    if n == 1 {
        open[last ^ 1] = true;
    }
    for (i, d) in DIRS.iter().enumerate() {
        let name = dir_name(*d);
        let want = if open[i] { "true" } else { "false" };
        let same = game.native_block_property(pos, name).map(|v| v == want).unwrap_or(true);
        if !same {
            game.native_set_block_property(pos, name, want);
        }
    }
}

// The tanks of one layer that touch each other sideways.
fn tank_layer(game: &Game<'_>, pos: [i32; 3]) -> Vec<[i32; 3]> {
    let mut cells: Vec<[i32; 3]> = vec![pos];
    let mut i = 0;
    while i < cells.len() && cells.len() < 32 {
        let p = cells[i];
        i += 1;
        for d in [[1, 0, 0], [-1, 0, 0], [0, 0, 1], [0, 0, -1]] {
            let q = add3(p, d);
            if !cells.contains(&q) && game.native_block(q) == TANK {
                cells.push(q);
            }
        }
    }
    let minx = cells.iter().map(|c| c[0]).min().unwrap_or(pos[0]);
    let maxx = cells.iter().map(|c| c[0]).max().unwrap_or(pos[0]);
    let minz = cells.iter().map(|c| c[2]).min().unwrap_or(pos[2]);
    let maxz = cells.iter().map(|c| c[2]).max().unwrap_or(pos[2]);
    let (w, d) = (maxx - minx + 1, maxz - minz + 1);
    if w == d && (w == 2 || w == 3) && cells.len() as i32 == w * d {
        cells
    } else {
        vec![pos]
    }
}

// The footprint of a tank layer. Layers stack into one tank only when their footprints are the same, as in the game.
fn tank_footprint(game: &Game<'_>, pos: [i32; 3]) -> Vec<(i32, i32)> {
    let mut v: Vec<(i32, i32)> = tank_layer(game, pos).iter().map(|c| (c[0], c[2])).collect();
    v.sort();
    v
}

fn stacked(game: &Game<'_>, a: [i32; 3], b: [i32; 3]) -> bool {
    game.native_block(b) == TANK && tank_footprint(game, a) == tank_footprint(game, b)
}

// A single tank set on top of a 2x2 or 3x3 tank grows into a whole layer: the missing tanks are placed and
// taken from the tanks you hold (all of them or nothing).
fn tank_extend(game: &mut Game<'_>, pos: [i32; 3]) {
    let below = [pos[0], pos[1] - 1, pos[2]];
    if game.native_block(below) != TANK || tank_layer(game, pos).len() != 1 {
        return;
    }
    let foot = tank_layer(game, below);
    let minx = foot.iter().map(|c| c[0]).min().unwrap_or(0);
    let maxx = foot.iter().map(|c| c[0]).max().unwrap_or(0);
    let minz = foot.iter().map(|c| c[2]).min().unwrap_or(0);
    let maxz = foot.iter().map(|c| c[2]).max().unwrap_or(0);
    let (w, d) = (maxx - minx + 1, maxz - minz + 1);
    if foot.len() < 2 || foot.len() as i32 != w * d || w > 3 || d > 3 {
        return;
    }
    if !foot.iter().any(|c| c[0] == pos[0] && c[2] == pos[2]) {
        return;
    }
    let mut missing: Vec<[i32; 3]> = Vec::new();
    for c in foot.iter() {
        let cell = [c[0], pos[1], c[2]];
        if cell == pos {
            continue;
        }
        if is_air(&game.native_block(cell).to_string()) {
            missing.push(cell);
        } else {
            return;
        }
    }
    let have = match game.held() {
        Some(h) if h.item.to_string() == "create:fluid_tank" => h.count as i32,
        _ => 0,
    };
    if !game.creative && have < missing.len() as i32 {
        return;
    }
    let Some(st) = game.pack.assets.registry.default_state(TANK) else { return };
    let dim = game.dim.id().to_string();
    for cell in missing {
        if game.native_set_block(&dim, cell, st, 3) && !game.creative {
            game.consume_held();
        }
    }
}

// A tank shows a cap where no tank lies above it and a base where none lies below. Tanks side by side
// form a block up to 3 by 3: corners get a window facing out, edges and the middle stay plain, a single
// column gets one window.
fn tank_sync(game: &mut Game<'_>, pos: [i32; 3]) {
    let below = stacked(game, pos, [pos[0], pos[1] - 1, pos[2]]);
    let above = stacked(game, pos, [pos[0], pos[1] + 1, pos[2]]);
    let cells = tank_layer(game, pos);
    let minx = cells.iter().map(|c| c[0]).min().unwrap_or(pos[0]);
    let maxx = cells.iter().map(|c| c[0]).max().unwrap_or(pos[0]);
    let minz = cells.iter().map(|c| c[2]).min().unwrap_or(pos[2]);
    let maxz = cells.iter().map(|c| c[2]).max().unwrap_or(pos[2]);
    let w = maxx - minx + 1;
    let d = maxz - minz + 1;
    let rect = cells.len() as i32 == w * d && w <= 3 && d <= 3;
    let mut shape = "window".to_string();
    if rect && w > 1 && d > 1 {
        let xs = if pos[0] == minx { "w" } else if pos[0] == maxx { "e" } else { "" };
        let zs = if pos[2] == minz { "n" } else if pos[2] == maxz { "s" } else { "" };
        shape = if xs.is_empty() || zs.is_empty() { "plain".to_string() } else { "window_".to_string() + zs + xs };
    }
    let wants = [("bottom", if below { "false" } else { "true" }), ("top", if above { "false" } else { "true" }), ("shape", shape.as_str())];
    for (prop, v) in wants {
        let same = game.native_block_property(pos, prop).map(|x| x == v).unwrap_or(true);
        if !same {
            game.native_set_block_property(pos, prop, v);
        }
    }
}

struct Ends {
    tanks: Vec<[i32; 3]>,
    worlds: Vec<[i32; 3]>,
    // cells where a hose pulley end hangs
    hoses: Vec<[i32; 3]>,
    // glass pipes passed, with the direction walked
    flows: Vec<([i32; 3], [i32; 3])>,
}

// Walks the pipes from `from` in direction `dir` and collects the ends: tanks and spouts, and world
// cells where an open pipe end (or an open pump end) touches the world.
fn walk(game: &mut Game<'_>, from: [i32; 3], dir: [i32; 3]) -> Ends {
    let mut ends = Ends { tanks: Vec::new(), worlds: Vec::new(), hoses: Vec::new(), flows: Vec::new() };
    let mut seen: HashSet<[i32; 3]> = HashSet::new();
    seen.insert(from);
    let mut stack: Vec<([i32; 3], [i32; 3])> = vec![(from, dir)];
    while let Some((p, d)) = stack.pop() {
        if seen.len() > 600 {
            break;
        }
        let q = add3(p, d);
        if !seen.insert(q) {
            continue;
        }
        let name = game.native_block(q).to_string();
        match name.as_str() {
            PIPE => {
                if !pipe_open(game, q, neg(d)) {
                    continue;
                }
                for e in DIRS.iter() {
                    if *e != neg(d) && pipe_open(game, q, *e) {
                        stack.push((q, *e));
                    }
                }
            }
            TANK => ends.tanks.push(q),
            BASIN_BLOCK => {}
            DRAIN => {
                if d != [0, -1, 0] {
                    ends.tanks.push(q);
                }
            }
            GLASS => {
                let a = game.native_block_property(q, "axis").and_then(|v| parse_axis(&v.to_string()));
                if a == Some(axis_of(d)) {
                    ends.flows.push((q, d));
                    stack.push((q, d));
                }
            }
            HOSE => {
                let f = game.native_block_property(q, "facing").and_then(|v| parse_dir(&v.to_string()));
                if let Some(f) = f {
                    if d == cw(f) {
                        let l = game.native_with_mod_block_entity(q, |e| get_f32(&e.nbt, "hl")).unwrap_or(0.0);
                        ends.hoses.push([q[0], q[1] - 1 - (l.floor() as i32), q[2]]);
                    }
                }
            }
            SPOUT => {
                if d != [0, 1, 0] {
                    ends.tanks.push(q);
                }
            }
            PUMP => {
                let f = game.native_block_property(q, "facing").and_then(|v| parse_dir(&v.to_string()));
                if let Some(f) = f {
                    if axis_of(f) == axis_of(d) {
                        stack.push((q, d));
                    }
                }
            }
            VALVE => {
                let f = game.native_block_property(q, "facing").and_then(|v| parse_dir(&v.to_string()));
                let on = game.native_block_property(q, "enabled").map(|v| v == "true").unwrap_or(false);
                if let Some(f) = f {
                    if on && axis_of(f) == axis_of(d) {
                        stack.push((q, d));
                    }
                }
            }
            _ => ends.worlds.push(q),
        }
    }
    ends
}

// ---- pools: a tank with the tanks touching it, or a spout on its own ----

struct Pool {
    cells: Vec<[i32; 3]>,
    fluid: String,
    amount: i32,
    each: i32,
}

fn pool_of(game: &mut Game<'_>, at: [i32; 3]) -> Pool {
    let is_tank = game.native_block(at) == TANK;
    let each = if is_tank {
        TANK_CAP
    } else if game.native_block(at) == BASIN_BLOCK {
        BASIN_CAP
    } else {
        SPOUT_CAP
    };
    let mut cells: Vec<[i32; 3]> = vec![at];
    if is_tank {
        let mut seen: HashSet<[i32; 3]> = HashSet::new();
        seen.insert(at);
        let mut i = 0;
        while i < cells.len() && cells.len() < 64 {
            let p = cells[i];
            i += 1;
            for d in DIRS.iter() {
                let q = add3(p, *d);
                if seen.contains(&q) {
                    continue;
                }
                if game.native_block(q) == TANK && (if d[1] == 0 { tank_layer(game, p).contains(&q) } else { tank_footprint(game, p) == tank_footprint(game, q) }) {
                    seen.insert(q);
                    cells.push(q);
                }
            }
        }
        cells.sort_by_key(|c| (c[1], c[0], c[2]));
    }
    let mut fluid = String::new();
    let mut amount = 0;
    for c in cells.iter() {
        if let Some((f, a)) = game.native_with_mod_block_entity(*c, |e| (get_text(&e.nbt, "fl"), get_int(&e.nbt, "fa", 0))) {
            if a > 0 {
                amount += a;
                if fluid.is_empty() {
                    fluid = f;
                }
            }
        }
    }
    Pool { cells, fluid, amount, each }
}

fn put_cell(game: &mut Game<'_>, c: [i32; 3], fl: &str, each: i32, ask: i32) -> i32 {
    let fl = fl.to_string();
    let took = game
        .native_with_mod_block_entity(c, move |e| {
            let cur = get_int(&e.nbt, "fa", 0);
            let curf = get_text(&e.nbt, "fl");
            if cur > 0 && curf != fl {
                return 0;
            }
            let add = (each - cur).max(0).min(ask);
            if add > 0 {
                fluid_put(&mut e.nbt, &fl, cur + add);
            }
            add
        })
        .unwrap_or(0);
    if took > 0 {
        game.native_block_entity_sync(c);
    }
    took
}

fn take_cell(game: &mut Game<'_>, c: [i32; 3], ask: i32) -> i32 {
    let took = game
        .native_with_mod_block_entity(c, move |e| {
            let cur = get_int(&e.nbt, "fa", 0);
            if cur <= 0 {
                return 0;
            }
            let curf = get_text(&e.nbt, "fl");
            let t = cur.min(ask);
            fluid_put(&mut e.nbt, &curf, cur - t);
            t
        })
        .unwrap_or(0);
    if took > 0 {
        game.native_block_entity_sync(c);
    }
    took
}

// The cells of a pool grouped by layer, lowest layer first. A layer fills and drains evenly.
fn pool_layers(pool: &Pool) -> Vec<Vec<[i32; 3]>> {
    let mut out: Vec<Vec<[i32; 3]>> = Vec::new();
    for c in pool.cells.iter() {
        if let Some(last) = out.last_mut() {
            if last[0][1] == c[1] {
                last.push(*c);
                continue;
            }
        }
        out.push(vec![*c]);
    }
    out
}

// Puts up to `want` of `fluid` into the pool, lowest layer first. Returns what went in.
fn pool_put(game: &mut Game<'_>, pool: &Pool, fluid: &str, want: i32) -> i32 {
    if want <= 0 || (pool.amount > 0 && pool.fluid != fluid) {
        return 0;
    }
    // a boiler with engines on it uses the water up as steam
    if fluid == "water" && boiler_water(game.ticks as i64, pool.cells[0], want) {
        return want;
    }
    let mut left = want;
    for layer in pool_layers(pool).iter() {
        let n = layer.len() as i32;
        while left > 0 {
            let share = ((left + n - 1) / n).max(1);
            let mut progress = 0;
            for c in layer.iter() {
                if left <= 0 {
                    break;
                }
                let t = put_cell(game, *c, fluid, pool.each, share.min(left));
                left -= t;
                progress += t;
            }
            if progress == 0 {
                break;
            }
        }
        if left <= 0 {
            break;
        }
    }
    want - left
}

// Takes up to `want` out of the pool, highest layer first. Returns what came out.
fn pool_take(game: &mut Game<'_>, pool: &Pool, want: i32) -> i32 {
    if want <= 0 || pool.amount <= 0 {
        return 0;
    }
    let mut left = want;
    for layer in pool_layers(pool).iter().rev() {
        let n = layer.len() as i32;
        while left > 0 {
            let share = ((left + n - 1) / n).max(1);
            let mut progress = 0;
            for c in layer.iter() {
                if left <= 0 {
                    break;
                }
                let t = take_cell(game, *c, share.min(left));
                left -= t;
                progress += t;
            }
            if progress == 0 {
                break;
            }
        }
        if left <= 0 {
            break;
        }
    }
    want - left
}

// ---- the world: source blocks drawn in, source blocks placed ----

fn world_source(game: &Game<'_>, p: [i32; 3]) -> Option<&'static str> {
    let name = game.native_block(p).to_string();
    if name == "minecraft:lava_cauldron" {
        return Some("lava");
    }
    if name == "minecraft:water_cauldron" {
        return match game.native_block_property(p, "level") {
            Some(v) if v != "3" => None,
            _ => Some("water"),
        };
    }
    let fluid = match name.as_str() {
        "minecraft:water" => "water",
        "minecraft:lava" => "lava",
        _ => return None,
    };
    match game.native_block_property(p, "level") {
        Some(v) if v == "0" => Some(fluid),
        Some(_) => None,
        None => Some(fluid),
    }
}

// Water with two water sources beside it renews itself, as in the game.
fn infinite_water(game: &Game<'_>, p: [i32; 3]) -> bool {
    let mut n = 0;
    for d in DIRS.iter() {
        if d[1] == 0 && world_source(game, add3(p, *d)) == Some("water") {
            n += 1;
        }
    }
    n >= 2
}

// What is left when a source block is drawn away: a cauldron stays, anything else becomes air.
fn world_empty(game: &mut Game<'_>, p: [i32; 3]) {
    let here = game.native_block(p).to_string();
    let dim = game.dim.id().to_string();
    if here == "minecraft:water_cauldron" || here == "minecraft:lava_cauldron" {
        if let Some(st) = game.pack.assets.registry.default_state("minecraft:cauldron") {
            game.native_set_block(&dim, p, st, 3);
            return;
        }
    }
    game.native_set_block(&dim, p, BlockStateId(0), 3);
}

fn place_fluid(game: &mut Game<'_>, p: [i32; 3], fluid: &str) -> bool {
    if game.native_block(p) == "minecraft:cauldron" {
        let cname = if fluid == "lava" { "minecraft:lava_cauldron" } else { "minecraft:water_cauldron" };
        let Some(st) = game.pack.assets.registry.default_state(cname) else { return false };
        let dim = game.dim.id().to_string();
        let ok = game.native_set_block(&dim, p, st, 3);
        if ok && fluid != "lava" {
            game.native_set_block_property(p, "level", "3");
        }
        return ok;
    }
    let name = match fluid {
        "water" => "minecraft:water",
        "lava" => "minecraft:lava",
        _ => return false,
    };
    let Some(st) = game.pack.assets.registry.default_state(name) else { return false };
    let dim = game.dim.id().to_string();
    game.native_set_block(&dim, p, st, 3)
}

// ---- the pump ----

// One step of a turning pump (every second tick, server side): draws fluid in from the ends at its
// back, hands it on to the ends at its front. The pump keeps a small buffer in its block entity.
// A block sound (source 4 is the block volume slider). A bucket sound for the fluid: lava has its own.
fn sfx(game: &mut Game<'_>, sound: &str, pos: [i32; 3], volume: f32, pitch: f32) {
    let at = [f64::from(pos[0]) + 0.5, f64::from(pos[1]) + 0.5, f64::from(pos[2]) + 0.5];
    let _ = game.native_play_local_sound(sound, at, volume, pitch, 0);
}

// The hit / break sound of the sound group of a block (the sound of a crack stage and of the block going).
fn block_sfx(game: &mut Game<'_>, sound: &str, pos: [i32; 3], volume: f32, pitch: f32) {
    if sound.is_empty() {
        return;
    }
    let name = if sound.contains(':') { sound.to_string() } else { String::from("minecraft:") + sound };
    sfx(game, &name, pos, volume, pitch);
}

fn bucket_sfx(game: &mut Game<'_>, fluid: &str, fill: bool, pos: [i32; 3]) {
    let lava = fluid.contains("lava");
    let ev = match (fill, lava) {
        (true, false) => "minecraft:item.bucket.fill",
        (true, true) => "minecraft:item.bucket.fill_lava",
        (false, false) => "minecraft:item.bucket.empty",
        (false, true) => "minecraft:item.bucket.empty_lava",
    };
    sfx(game, ev, pos, 0.8, 1.0);
}

// The way a pump sends its fluid: out of the front (the way it faces) while it turns forwards, out of the back when
// it turns the other way (PumpBlockEntity: it pulls on the side that is not the front unless it is reversed).
fn pump_flow(front: [i32; 3], speed: f32) -> [i32; 3] {
    // reversed from Create's rule on request: out of the back while it turns forwards
    if speed >= 0.0 {
        neg(front)
    } else {
        front
    }
}

fn pump_step(game: &mut Game<'_>, pos: [i32; 3], nbt: &mut Compound, me: &Node, speed: f32) {
    if game.serving.is_none() && game.options.dedicated.is_none() {
        return;
    }
    let rpm = speed.abs();
    if rpm < 1.0 {
        return;
    }
    if (game.ticks as i64 + i64::from(pos[0]) + i64::from(pos[2])).rem_euclid(2) != 0 {
        return;
    }
    let rate = ((rpm * 4.0) as i32).clamp(4, BUCKET);
    let flow = pump_flow(me.front, speed);
    let outs = walk(game, pos, flow);
    let ins = walk(game, pos, neg(flow));
    let mut out_cells: HashSet<[i32; 3]> = HashSet::new();
    for c in outs.tanks.iter().chain(outs.worlds.iter()) {
        out_cells.insert(*c);
    }
    let mut in_cells: HashSet<[i32; 3]> = HashSet::new();
    for c in ins.tanks.iter().chain(ins.worlds.iter()) {
        in_cells.insert(*c);
    }
    let mut fluid = get_text(nbt, "fl");
    let mut amt = get_int(nbt, "fa", 0);
    let mut moved = false;
    // draw in from tanks and spouts at the back
    let mut want = rate.min(PUMP_CAP - amt);
    for c in ins.tanks.iter() {
        if want <= 0 {
            break;
        }
        if out_cells.contains(c) {
            continue;
        }
        let pool = pool_of(game, *c);
        if pool.cells.iter().any(|x| out_cells.contains(x)) {
            continue;
        }
        if pool.amount <= 0 || (amt > 0 && pool.fluid != fluid) {
            continue;
        }
        let got = pool_take(game, &pool, want);
        if got > 0 {
            fluid = pool.fluid.clone();
            amt += got;
            want -= got;
            moved = true;
        }
    }
    // draw in a source block from an open end at the back, paced by the speed
    let pace = ((BUCKET / rate).max(1)) as i64;
    if PUMP_CAP - amt >= BUCKET && (game.ticks as i64 / 2).rem_euclid(pace) == 0 {
        let dim = game.dim.id().to_string();
        for c in ins.worlds.iter() {
            if out_cells.contains(c) {
                continue;
            }
            let Some(wf) = world_source(game, *c) else { continue };
            if amt > 0 && fluid != wf {
                continue;
            }
            if !(wf == "water" && infinite_water(game, *c)) {
                world_empty(game, *c);
            }
            fluid = wf.to_string();
            amt += BUCKET;
            moved = true;
            bucket_sfx(game, wf, true, *c);
            break;
        }
    }
    // draw in from the water or lava body where a hose pulley hangs
    if PUMP_CAP - amt >= BUCKET && (game.ticks as i64 / 2).rem_euclid(pace) == 0 {
        let dim = game.dim.id().to_string();
        for c in ins.hoses.iter() {
            let Some((src, wf, infinite)) = hose_source(game, *c) else { continue };
            if amt > 0 && fluid != wf {
                continue;
            }
            if !infinite {
                game.native_set_block(&dim, src, BlockStateId(0), 3);
            }
            fluid = wf.to_string();
            amt += BUCKET;
            moved = true;
            bucket_sfx(game, wf, true, *c);
            break;
        }
    }
    // hand on to tanks and spouts at the front
    // the fluid is shared out evenly between the tanks and spouts at the front, not poured into the first
    let mut give = rate.min(amt);
    let targets: Vec<[i32; 3]> = outs.tanks.iter().filter(|c| !in_cells.contains(*c)).copied().collect();
    let mut targets_left = targets.len() as i32;
    for c in targets.iter() {
        if give <= 0 {
            break;
        }
        let pool = pool_of(game, *c);
        if pool.cells.iter().any(|x| in_cells.contains(x)) {
            targets_left -= 1;
            continue;
        }
        let share = ((give + targets_left - 1) / targets_left.max(1)).max(1);
        let put = pool_put(game, &pool, &fluid, share);
        amt -= put;
        give -= put;
        if put > 0 {
            moved = true;
        }
        targets_left -= 1;
    }
    // place a source block at an open end at the front once a bucket is ready
    if amt >= BUCKET && !fluid.is_empty() {
        for c in outs.worlds.iter() {
            if in_cells.contains(c) {
                continue;
            }
            let here = game.native_block(*c).to_string();
            if (is_air(&here) || here == "minecraft:cauldron") && place_fluid(game, *c, &fluid) {
                amt -= BUCKET;
                moved = true;
                bucket_sfx(game, &fluid, false, *c);
                break;
            }
        }
    }
    if amt >= BUCKET && !fluid.is_empty() {
        for c in outs.hoses.iter() {
            if hose_place(game, *c, &fluid) {
                amt -= BUCKET;
                moved = true;
                bucket_sfx(game, &fluid, false, *c);
                break;
            }
        }
    }
    // a pump that has something to move and moves nothing says why (every five seconds or so)
    if !moved && (game.ticks as i64 + i64::from(pos[0])).rem_euclid(100) < 2 {
        let (bf, ba) = match ins.tanks.first().copied() {
            Some(c) => {
                let pl = pool_of(game, c);
                (pl.fluid, pl.amount)
            }
            None => (String::new(), -1),
        };
        if ba > 0 || amt > 0 {
            let line = "Create pump: not moving. back tank '".to_string()
                + &bf
                + "' "
                + &ba.to_string()
                + " mB, buffer '"
                + &fluid
                + "' "
                + &amt.to_string()
                + " mB, front: "
                + &outs.tanks.len().to_string()
                + " tanks, "
                + &outs.worlds.len().to_string()
                + " open, back: "
                + &ins.tanks.len().to_string()
                + " tanks, "
                + &ins.worlds.len().to_string()
                + " open";
            say(game, &line);
        }
    }
    if moved && (game.ticks as i64 + i64::from(pos[0])).rem_euclid(30) < 2 {
        sfx(game, "minecraft:block.water.ambient", pos, 0.4, 0.8);
    }
    if moved && !fluid.is_empty() {
        let mut flows: Vec<([i32; 3], [i32; 3])> = outs.flows.clone();
        for (c, d) in ins.flows.iter() {
            flows.push((*c, neg(*d)));
        }
        stamp_flow(game, &flows, &fluid);
    }
    fluid_put(nbt, &fluid, amt);
}

// ---- the hose pulley ----
// Turning one way lowers the hose (until something solid is in the way), the other way raises it. The
// hose end is an open end for the pump: it draws water or lava from the body it hangs in (the highest
// source first; a big body of water never runs out) and puts source blocks down where it is free.

fn hose_free(game: &Game<'_>, p: [i32; 3]) -> bool {
    let n = game.native_block(p).to_string();
    is_air(&n) || n == "minecraft:water" || n == "minecraft:lava" || n == ROPE || n == MAGNET
}

// The hose is also made of real blocks in the air cells under the pulley (a rope column and the magnet at
// its tip), so it stays visible when the pulley block itself is out of view. Water cells are drawn by the
// block entity instead.
fn hose_blocks(game: &mut Game<'_>, pos: [i32; 3], l: f32, moving: bool) {
    if game.serving.is_none() && game.options.dedicated.is_none() {
        return;
    }
    let count = l.floor() as i32;
    let dim = game.dim.id().to_string();
    for k in 1..=(HOSE_MAX as i32 + 2) {
        let cell = [pos[0], pos[1] - k, pos[2]];
        let here = game.native_block(cell).to_string();
        // while the hose moves the block entity draws the last rope piece and the magnet smoothly
        let rope_to = if moving { count - 1 } else { count };
        let want = if k <= rope_to { Some(ROPE) } else if k == count + 1 && !moving { Some(MAGNET) } else { None };
        match want {
            Some(w) => {
                if is_air(&here) || here == "minecraft:water" || here == "minecraft:lava" || ((here == ROPE || here == MAGNET) && here != w) {
                    let wet = here == "minecraft:water";
                    if let Some(st) = game.pack.assets.registry.default_state(w) {
                        if game.native_set_block(&dim, cell, st, 3) && wet {
                            game.native_set_block_property(cell, "waterlogged", "true");
                        }
                    }
                }
            }
            None => {
                if here == ROPE || here == MAGNET {
                    // the cell gets its water or lava back when the fluid lies beside it
                    let mut back = "";
                    if game.native_block_property(cell, "waterlogged").map(|v| v == "true").unwrap_or(false) {
                        back = "water";
                    }
                    for d in DIRS.iter() {
                        if back == "water" {
                            break;
                        }
                        let nb = game.native_block(add3(cell, *d)).to_string();
                        if nb == "minecraft:lava" {
                            back = "lava";
                            break;
                        }
                        if nb == "minecraft:water" {
                            back = "water";
                        }
                    }
                    if back.is_empty() || !place_fluid(game, cell, back) {
                        game.native_set_block(&dim, cell, BlockStateId(0), 3);
                    }
                }
            }
        }
    }
}

fn hose_tick(game: &mut Game<'_>, pos: [i32; 3], nbt: &mut Compound, speed: f32) -> bool {
    if game.serving.is_none() && game.options.dedicated.is_none() {
        return false;
    }
    if speed.abs() < 1.0 {
        return false;
    }
    let l = get_f32(nbt, "hl");
    let mut n = (l + speed * 0.002).clamp(0.0, HOSE_MAX);
    if n > l {
        // HosePulleyBlockEntity.tick: look at the lowest cell the magnet reaches into (ceil of the length), and
        // when it is taken stop with the length cut to a whole number, so the magnet rests flush on the block
        // instead of hanging inside it (a fractional stop also drew the magnet twice: the block and the animation).
        let cell = [pos[0], pos[1] - 1 - (n.ceil() as i32), pos[2]];
        if !hose_free(game, cell) {
            n = n.floor();
        }
    }
    if n != l {
        put_f32(nbt, "hl", n);
        true
    } else {
        false
    }
}

fn hose_source(game: &Game<'_>, end: [i32; 3]) -> Option<([i32; 3], &'static str, bool)> {
    // the tip may sit in a cell already drained: then look just below it
    let mut end = end;
    if !matches!(game.native_block(end).to_string().as_str(), "minecraft:water" | "minecraft:lava") {
        let mut found = [end[0], end[1] - 1, end[2]];
        for d in [[0, -1, 0], [1, 0, 0], [-1, 0, 0], [0, 0, 1], [0, 0, -1]] {
            let c = add3(end, d);
            if matches!(game.native_block(c).to_string().as_str(), "minecraft:water" | "minecraft:lava") {
                found = c;
                break;
            }
        }
        end = found;
    }
    let name = game.native_block(end).to_string();
    let fluid = match name.as_str() {
        "minecraft:water" => "water",
        "minecraft:lava" => "lava",
        _ => return None,
    };
    let mut seen: HashSet<[i32; 3]> = HashSet::new();
    seen.insert(end);
    let mut queue: Vec<[i32; 3]> = vec![end];
    let mut i = 0;
    let mut best: Option<[i32; 3]> = None;
    while i < queue.len() && queue.len() < 400 {
        let p = queue[i];
        i += 1;
        if game.native_block_property(p, "level").map(|v| v == "0").unwrap_or(false) {
            best = match best {
                Some(b) if b[1] > p[1] => Some(b),
                _ => Some(p),
            };
        }
        for d in DIRS.iter() {
            let q = add3(p, *d);
            if seen.contains(&q) {
                continue;
            }
            if game.native_block(q) == name {
                seen.insert(q);
                queue.push(q);
            }
        }
    }
    let big = queue.len() >= 400;
    best.map(|b| (b, fluid, big && fluid == "water"))
}

// Output as in the game: the fluid fills the space around the tip from the lowest layer up, spreading
// sideways, one source block per bucket. The space is searched through air and flowing fluid.
fn hose_place(game: &mut Game<'_>, end: [i32; 3], fluid: &str) -> bool {
    let wn = match fluid {
        "water" => "minecraft:water",
        "lava" => "minecraft:lava",
        _ => return false,
    };
    let start = end;
    let mut seen: HashSet<[i32; 3]> = HashSet::new();
    seen.insert(start);
    let mut queue: Vec<[i32; 3]> = vec![start];
    let mut best: Option<[i32; 3]> = None;
    let mut i = 0;
    while i < queue.len() && queue.len() < 300 {
        let p = queue[i];
        i += 1;
        let here = game.native_block(p).to_string();
        let flowing = here == wn && game.native_block_property(p, "level").map(|v| v != "0").unwrap_or(false);
        if is_air(&here) || flowing {
            best = match best {
                Some(b) if b[1] <= p[1] => Some(b),
                _ => Some(p),
            };
        }
        for d in DIRS.iter() {
            let q = add3(p, *d);
            if seen.contains(&q) || q[1] > start[1] + 1 || (q[0] - start[0]).abs() > 12 || (q[2] - start[2]).abs() > 12 {
                continue;
            }
            let nb = game.native_block(q).to_string();
            if is_air(&nb) || nb == wn || nb == MAGNET || nb == ROPE {
                seen.insert(q);
                queue.push(q);
            }
        }
    }
    match best {
        Some(b) => place_fluid(game, b, fluid),
        None => false,
    }
}

// ---- glass pipes show the fluid moving through them ----
// A pump stamps the glass pipes it moves fluid through (fluid, direction, time). The block entity draws
// a moving stripe pattern while the stamp is fresh; the pipe clears it a little after the pump stops.

fn stamp_flow(game: &mut Game<'_>, flows: &[([i32; 3], [i32; 3])], fluid: &str) {
    let now = game.ticks as i32;
    for (c, d) in flows.iter() {
        let idx = DIRS.iter().position(|x| x == d).unwrap_or(0) as i32;
        let fl = fluid.to_string();
        let changed = game
            .native_with_mod_block_entity(*c, move |e| {
                let old = get_text(&e.nbt, "ff");
                let oi = get_int(&e.nbt, "fd", -1);
                put_int(&mut e.nbt, "ft", now);
                if old != fl || oi != idx {
                    e.nbt.insert(JavaString::from("ff"), Tag::String(JavaString::from(fl.as_str())));
                    put_int(&mut e.nbt, "fd", idx);
                    true
                } else {
                    false
                }
            })
            .unwrap_or(false);
        if changed {
            game.native_block_entity_sync(*c);
        }
    }
}

fn flow_expire(game: &mut Game<'_>, pos: [i32; 3], nbt: &mut Compound) {
    if get_text(nbt, "ff").is_empty() {
        return;
    }
    let now = game.ticks as i32;
    if now.wrapping_sub(get_int(nbt, "ft", now)) > 12 {
        nbt.remove(&JavaString::from("ff"));
        nbt.remove(&JavaString::from("fd"));
        game.native_block_entity_sync(pos);
    }
}

// ---- the item drain: empties full buckets (put in by hand, thrown on top, or carried by a belt) ----

const DRAIN_TIME: i32 = 30;

// Loads a full bucket into the drain: it is held for a while, tipped and emptied, then given back.
fn drain_load(nbt: &mut Compound, item: &str, now: i32) -> bool {
    let Some(fl) = bucket_fluid(item) else { return false };
    if !get_text(nbt, "hi").is_empty() {
        return false;
    }
    let cur = get_int(nbt, "fa", 0);
    let cf = get_text(nbt, "fl");
    if cur + BUCKET > SPOUT_CAP || (cur > 0 && cf != fl) {
        return false;
    }
    nbt.insert(JavaString::from("hi"), Tag::String(JavaString::from(item)));
    put_int(nbt, "ht", now);
    true
}

fn drain_accept(game: &mut Game<'_>, pos: [i32; 3], item: &str) -> bool {
    let it = item.to_string();
    let now = game.ticks as i32;
    let ok = game.native_with_mod_block_entity(pos, move |e| drain_load(&mut e.nbt, &it, now)).unwrap_or(false);
    if ok {
        game.native_block_entity_sync(pos);
        let fl = bucket_fluid(item).unwrap_or("water");
        bucket_sfx(game, fl, false, pos);
    }
    ok
}

fn drain_tick(game: &mut Game<'_>, pos: [i32; 3], nbt: &mut Compound) {
    let now = game.ticks as i32;
    let held = get_text(nbt, "hi");
    if !held.is_empty() {
        if now.wrapping_sub(get_int(nbt, "ht", now)) >= DRAIN_TIME {
            if let Some(fl) = bucket_fluid(&held) {
                let amt = get_int(nbt, "fa", 0);
                fluid_put(nbt, fl, amt + BUCKET);
            }
            nbt.remove(&JavaString::from("hi"));
            nbt.remove(&JavaString::from("ht"));
            let at = [f64::from(pos[0]) + 0.5, f64::from(pos[1]) + 1.0, f64::from(pos[2]) + 0.5];
            game.spawn_item(stack_of("minecraft:bucket", 1), at, [0.0, 0.15, 0.0], 10);
            game.native_block_entity_sync(pos);
        }
        return;
    }
    let dim = game.dim.id().to_string();
    let (x, y, z) = (f64::from(pos[0]), f64::from(pos[1]), f64::from(pos[2]));
    let found = game.native_item_entities(&dim, [x, y + 0.6, z], [x + 1.0, y + 1.9, z + 1.0]);
    for e in found {
        if e.stack.count == 0 || bucket_fluid(&e.stack.item).is_none() {
            continue;
        }
        let mut probe = nbt.clone();
        if !drain_load(&mut probe, &e.stack.item, now) {
            continue;
        }
        let mut rest = e.stack.clone();
        rest.count -= 1;
        if game.native_set_item_entity(&dim, e.id, rest) {
            drain_load(nbt, &e.stack.item, now);
            game.native_block_entity_sync(pos);
            return;
        }
    }
}

// ---- the valve ----
// Turning one way opens it, the other way closes it. A new valve starts open. The enabled state shows
// it and lets the pump through.

fn valve_tick(game: &mut Game<'_>, pos: [i32; 3], nbt: &mut Compound, speed: f32) {
    if game.serving.is_none() && game.options.dedicated.is_none() {
        return;
    }
    let mut open = if nbt.get(&JavaString::from("vo")).is_some() { get_f32(nbt, "vo") } else { 1.0 };
    if speed.abs() >= 1.0 {
        open = (open + speed * 0.004).clamp(0.0, 1.0);
    }
    put_f32(nbt, "vo", open);
    let want = if open >= 0.5 { "true" } else { "false" };
    let same = game.native_block_property(pos, "enabled").map(|v| v == want).unwrap_or(true);
    if !same {
        game.native_set_block_property(pos, "enabled", want);
    }
}

// ---- the spout: fills empty buckets that lie on a depot or ride a belt under it ----

const SPOUT_TIME: i64 = 20;
// Java: the fill happens with 5 of the 20 ticks left
const SPOUT_FILL_AT: i64 = 15;

// What waits under the spout: a bucket, or powdered obsidian for the sturdy sheet. 1 on a depot (the fill
// takes a moment, with a stream), 2 on a belt, 0 for nothing.
fn spout_target(game: &mut Game<'_>, below: [i32; 3], want: &str) -> u8 {
    if let Some(Some((item, _))) = depot_at(game, below) {
        if item == want {
            return 1;
        }
    }
    if game.native_block(below) == "create:belt" {
        let w = want.to_string();
        let has = game
            .native_with_mod_block_entity(below, move |e| belt_items(&e.nbt).iter().any(|b| b.item == w && (b.count == 1 || w != "minecraft:bucket")))
            .unwrap_or(false);
        if has {
            return 2;
        }
    }
    0
}

// Where the spout works: the depot or belt one or two blocks under it (Create puts the spout two above
// the belt, with the nozzle between). Nothing found gives the block right under it.
fn spout_floor(game: &Game<'_>, pos: [i32; 3]) -> [i32; 3] {
    for k in 1..=2 {
        let p = [pos[0], pos[1] - k, pos[2]];
        let n = game.native_block(p).to_string();
        if n == DEPOT_BLOCK || n == "create:belt" {
            return p;
        }
        if !is_air(&n) {
            break;
        }
    }
    [pos[0], pos[1] - 1, pos[2]]
}

// The spout wants the item held in the middle of the belt piece under it.
fn spout_holds(game: &mut Game<'_>, belt: [i32; 3], item: &str) -> bool {
    let mut up = [belt[0], belt[1] + 1, belt[2]];
    if game.native_block(up) != SPOUT {
        up = [belt[0], belt[1] + 2, belt[2]];
        if game.native_block(up) != SPOUT || spout_floor(game, up) != belt {
            return false;
        }
    }
    let (fluid, amt) = game
        .native_with_mod_block_entity(up, |e| (get_text(&e.nbt, "fl"), get_int(&e.nbt, "fa", 0)))
        .unwrap_or((String::new(), 0));
    if item == "minecraft:bucket" {
        return amt >= BUCKET && fluid_bucket(&fluid).is_some();
    }
    item == "create:powdered_obsidian" && fluid == "lava" && amt >= 500
}

fn spout_tick(game: &mut Game<'_>, pos: [i32; 3], nbt: &mut Compound) {
    let fluid = get_text(nbt, "fl");
    let amt = get_int(nbt, "fa", 0);
    let working = get_int(nbt, "sw", 0) == 1;
    let below = spout_floor(game, pos);
    let full = fluid_bucket(&fluid);
    let mut job: Option<(&str, &str, i32, u8)> = None;
    if amt >= BUCKET {
        if let Some(f) = full {
            let k = spout_target(game, below, "minecraft:bucket");
            if k != 0 {
                job = Some(("minecraft:bucket", f, BUCKET, k));
            }
        }
    }
    if job.is_none() && fluid == "lava" && amt >= 500 {
        let k = spout_target(game, below, "create:powdered_obsidian");
        if k != 0 {
            job = Some(("create:powdered_obsidian", "create:unprocessed_obsidian_sheet_s1", 500, k));
        }
    }
    let Some((from, to, cost, kind)) = job else {
        if working {
            // SpoutBlockEntity: the item is filled 15 ticks in and the stream goes on until the 20th
            let done_at = get_int(nbt, "sd", 0) == 1;
            if done_at && (game.ticks as i64) - i64::from(get_int(nbt, "st", 0)) < SPOUT_TIME {
                return;
            }
            put_int(nbt, "sw", 0);
            put_int(nbt, "sd", 0);
            nbt.remove(&JavaString::from("sf"));
            game.native_block_entity_sync(pos);
        }
        return;
    };
    // SpoutBlockEntity: the sound and the 20 ticks of filling start together, on a depot and on a belt
    if !working {
        put_int(nbt, "sw", 1);
        put_int(nbt, "sd", 0);
        put_int(nbt, "st", game.ticks as i32);
        put_text(nbt, "sf", &fluid);
        game.native_block_entity_sync(pos);
        sfx(game, "create:spout", pos, 0.75, 0.9 + 0.2 * fan_rand());
        return;
    }
    if (game.ticks as i64) - i64::from(get_int(nbt, "st", 0)) < SPOUT_FILL_AT {
        return;
    }
    let mut done = false;
    if let Some(Some((item, count))) = depot_at(game, below) {
        if item == from {
            if count <= 1 {
                depot_set(game, below, Some((to.to_string(), 1)));
            } else {
                depot_set(game, below, Some((item.clone(), count - 1)));
                // the filled one stays on the depot beside the rest; only with no room left does it drop
                if !depot_push_all(game, below, to, 1) {
                    let at = [f64::from(below[0]) + 0.5, f64::from(below[1]) + 1.0, f64::from(below[2]) + 0.5];
                    game.spawn_item(stack_of(to, 1), at, [0.0, 0.0, 0.0], 10);
                }
            }
            done = true;
        }
    }
    if !done && game.native_block(below) == "create:belt" {
        let name = to.to_string();
        let src = from.to_string();
        done = game
            .native_with_mod_block_entity(below, move |e| {
                let mut v = belt_items(&e.nbt);
                let idx = v.iter().position(|b| b.item == src && (b.count == 1 || src != "minecraft:bucket"));
                match idx {
                    Some(i) => {
                        if v[i].count > 1 {
                            v[i].count -= 1;
                            let extra = BeltItem { item: name, count: 1, p: (v[i].p + 0.05).min(1.0), moving: v[i].moving, pt: 0, pm: 0 };
                            v.push(extra);
                        } else {
                            v[i].item = name;
                        }
                        belt_store(&mut e.nbt, &v);
                        true
                    }
                    None => false,
                }
            })
            .unwrap_or(false);
        if done {
            game.native_block_entity_sync(below);
        }
    }
    if done {
        bucket_sfx(game, &fluid, true, pos);
        fluid_put(nbt, &fluid, amt - cost);
        // the stream keeps running (and is drawn) until the end of the 20 ticks
        put_int(nbt, "sd", 1);
        game.native_block_entity_sync(pos);
    }
}

// Pipes, tanks and spouts tick every fifth tick.
fn fluid_tick(game: &mut Game<'_>, pos: [i32; 3], entity: &mut ModBlockEntity) {
    if game.serving.is_none() && game.options.dedicated.is_none() {
        return;
    }
    let name = game.native_block(pos).to_string();
    if name == PIPE {
        pipe_sync(game, pos);
        // the pieces drawn at the ends depend on the neighbours: when one changes, send a fresh picture
        let sig: String = DIRS.iter().map(|d| char::from(b'0' + pipe_attachment(game, pos, *d))).collect();
        if get_text(&entity.nbt, "as") != sig {
            entity.nbt.insert(JavaString::from("as"), Tag::String(JavaString::from(sig.as_str())));
            game.native_block_entity_sync(pos);
        }
        return;
    }
    if (game.ticks as i64 + i64::from(pos[0]) + i64::from(pos[1]) + i64::from(pos[2])).rem_euclid(5) != 0 {
        return;
    }
    if name == TANK {
        if get_int(&entity.nbt, "ex", 0) == 0 {
            put_int(&mut entity.nbt, "ex", 1);
            tank_extend(game, pos);
        }
        tank_sync(game, pos);
    } else if name == SPOUT || name == DRAIN {
        let snap = |n: &Compound| (get_text(n, "fl"), get_int(n, "fa", 0), get_int(n, "sw", 0), get_text(n, "hi"));
        let before = snap(&entity.nbt);
        if name == SPOUT {
            spout_tick(game, pos, &mut entity.nbt);
        } else {
            drain_tick(game, pos, &mut entity.nbt);
        }
        // send the new state once the tick has written it, so the window sees the fluid and the bucket
        if snap(&entity.nbt) != before {
            game.native_block_entity_sync(pos);
        }
    } else if name == GLASS {
        flow_expire(game, pos, &mut entity.nbt);
    }
}

// ---- buckets and the info line ----

fn give_item(game: &mut Game<'_>, pos: [i32; 3], item: &str) {
    let at = at_player(game, pos);
    game.spawn_item(stack_of(item, 1), at, [0.0, 0.0, 0.0], 0);
}

// A bucket on a tank or spout: a full one pours in, an empty one takes a bucket out.
fn bucket_click(game: &mut Game<'_>, pos: [i32; 3]) -> bool {
    let Some(item) = game.held().map(|h| h.item.to_string()) else { return false };
    if game.native_block(pos) == DRAIN && bucket_fluid(&item).is_some() {
        if drain_accept(game, pos, &item) {
            if !game.creative {
                game.consume_held();
            }
            return true;
        }
        return false;
    }
    let pool = pool_of(game, pos);
    let total = pool.each * pool.cells.len() as i32;
    if let Some(fl) = bucket_fluid(&item) {
        let fits = total - pool.amount >= BUCKET && (pool.amount == 0 || pool.fluid == fl);
        if !fits {
            return false;
        }
        pool_put(game, &pool, fl, BUCKET);
        if !game.creative {
            game.consume_held();
            give_item(game, pos, "minecraft:bucket");
        }
        return true;
    }
    if item == "minecraft:bucket" {
        // the fluid may be stored with or without its namespace
        let name = pool.fluid.trim_start_matches("minecraft:").to_string();
        let Some(full) = fluid_bucket(&name) else {
            say(game, &("Create: nothing to take out of here (fluid '".to_string() + &pool.fluid + "', " + &pool.amount.to_string() + " mB)"));
            return true;
        };
        if pool.amount < BUCKET {
            say(game, &("Create: only ".to_string() + &pool.amount.to_string() + " mB in here, a bucket needs 1000"));
            return true;
        }
        pool_take(game, &pool, BUCKET);
        if !game.creative {
            game.consume_held();
        }
        give_item(game, pos, full);
        return true;
    }
    false
}

fn pump_info(game: &mut Game<'_>, pos: [i32; 3], me: &Node) {
    let speed = game.native_with_mod_block_entity(pos, |e| get_f32(&e.nbt, "speed")).unwrap_or(0.0);
    let amt = game.native_with_mod_block_entity(pos, |e| get_int(&e.nbt, "fa", 0)).unwrap_or(0);
    let flow = pump_flow(me.front, speed);
    let outs = walk(game, pos, flow);
    let ins = walk(game, pos, neg(flow));
    let s = sect();
    let line = s.clone()
        + "7Pump: "
        + &s
        + "f"
        + &(speed as i32).to_string()
        + " rpm, buffer "
        + &amt.to_string()
        + " mB"
        + &s
        + "7 | back: "
        + &s
        + "f"
        + &ins.tanks.len().to_string()
        + " tanks, "
        + &ins.worlds.len().to_string()
        + " open"
        + &s
        + "7 | front: "
        + &s
        + "f"
        + &outs.tanks.len().to_string()
        + " tanks, "
        + &outs.worlds.len().to_string()
        + " open";
    game.native_chat(&line);
}

fn fluid_info(game: &mut Game<'_>, pos: [i32; 3], name: &str) {
    let pool = pool_of(game, pos);
    let total = pool.each * pool.cells.len() as i32;
    let label = match name {
        TANK => "Fluid Tank",
        DRAIN => "Item Drain",
        _ => "Spout",
    };
    let what = if pool.amount > 0 { fluid_title(&pool.fluid) } else { "empty" };
    if name == SPOUT {
        let mut touching = 0;
        let mut open = 0;
        for d in DIRS.iter() {
            let q = add3(pos, *d);
            if game.native_block(q) == PIPE {
                touching += 1;
                if pipe_open(game, q, neg(*d)) {
                    open += 1;
                }
            }
        }
        let t = sect();
        let line = t.clone() + "7Spout: " + &t + "f" + &touching.to_string() + " pipes touch it, " + &open.to_string() + " open towards it";
        game.native_chat(&line);
        let below = spout_floor(game, pos);
        let under = match depot_at(game, below) {
            Some(Some((item, n))) => format!("depot holds {} x{}", item, n),
            Some(None) => "empty depot".to_string(),
            None => game.native_block(below).to_string(),
        };
        let line = t.clone() + "7Under it: " + &t + "f" + &under + &t + "7 | filling: " + &t + "f" + &(game.native_with_mod_block_entity(pos, |e| get_int(&e.nbt, "sw", 0)).unwrap_or(0)).to_string();
        game.native_chat(&line);
    }
    if name == DRAIN {
        let held = game.native_with_mod_block_entity(pos, |e| get_text(&e.nbt, "hi")).unwrap_or_default();
        let t = sect();
        let line = t.clone() + "7Bucket being emptied: " + &t + "f" + (if held.is_empty() { "none" } else { held.as_str() });
        game.native_chat(&line);
    }
    let s = sect();
    let line = s.clone()
        + "7"
        + label
        + ": "
        + &s
        + "f"
        + what
        + " "
        + &pool.amount.to_string()
        + &s
        + "7 / "
        + &s
        + "f"
        + &total.to_string()
        + &s
        + "7 mB";
    game.native_chat(&line);
}

// A new pipe lies along the axis you look along; a new tank gets its window.
fn fluid_placement(
    level: &GameLevel<'_>,
    state: BlockStateId,
    context: &PlacementContext,
    name: &str,
    answer: &mut Option<Option<BlockStateId>>,
) {
    if name == GLASS {
        let look = nearest_looking(context.yaw, context.pitch);
        if let Some(s) = level.native_state_with_property(state, "axis", axis_char(axis_of(look))) {
            *answer = Some(Some(s));
        }
        return;
    }
    if name == TANK {
        if let Some(s) = level.native_state_with_property(state, "shape", "window") {
            *answer = Some(Some(s));
        }
        return;
    }
    let look = nearest_looking(context.yaw, context.pitch);
    let mut st = Some(state);
    for d in [look, neg(look)] {
        st = st.and_then(|s| level.native_state_with_property(s, dir_name(d), "true"));
    }
    if let Some(s) = st {
        *answer = Some(Some(s));
    }
}

// ---- round 3: millstone, mechanical saw, crushing wheel, mechanical crafter ----
// Recipes are read from Creates own recipe files when the pack carries them (types create:milling,
// create:crushing, create:cutting and create:mechanical_crafting, through the games table of custom
// recipes); the small tables below are the fallback. All four machines only run on the server side.

struct Rec {
    time: i32,
    outs: Vec<(String, u32, f32)>,
}

// A cheap repeatable random number between 0 and 1.
fn pseudo(game: &Game<'_>, pos: [i32; 3], salt: i32) -> f32 {
    let mut h = (game.ticks as u64) ^ (pos[0] as i64 as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15);
    h ^= (pos[1] as i64 as u64).wrapping_mul(0xC2B2_AE3D_27D4_EB4F);
    h ^= (pos[2] as i64 as u64).wrapping_mul(0x1656_67B1_9E37_79F9);
    h ^= (salt as i64 as u64).wrapping_mul(0x27D4_EB2F_1656_67C5);
    h ^= h >> 33;
    h = h.wrapping_mul(0xFF51_AFD7_ED55_8CCD);
    h ^= h >> 33;
    ((h >> 40) as f32) / 16_777_216.0
}

fn json_ingredient(v: &serde_json::Value) -> Option<serde_json::Value> {
    if let Some(s) = v.as_str() {
        return Some(serde_json::Value::String(s.to_string()));
    }
    if let Some(s) = v.get("item").and_then(|x| x.as_str()) {
        return Some(serde_json::Value::String(s.to_string()));
    }
    if let Some(s) = v.get("tag").and_then(|x| x.as_str()) {
        return Some(serde_json::Value::String(String::from("#") + s));
    }
    None
}

fn ingredient_has(game: &Game<'_>, v: &serde_json::Value, item: &str) -> bool {
    let Some(j) = json_ingredient(v) else { return false };
    match game.native_recipe_ingredient(&j) {
        Some(ing) => ing.0.contains(item),
        None => false,
    }
}

// A recipe of type `kind` with one ingredient that fits `item`, from the packs recipe files.
fn custom_rec(game: &Game<'_>, kind: &str, item: &str) -> Option<Rec> {
    for r in game.native_recipes_of_type(kind) {
        let j: &serde_json::Value = &r.json;
        let Some(ings) = j.get("ingredients").and_then(|v| v.as_array()) else { continue };
        if ings.len() != 1 || !ingredient_has(game, &ings[0], item) {
            continue;
        }
        let time = j.get("processing_time").and_then(|v| v.as_i64()).unwrap_or(100) as i32;
        let mut outs: Vec<(String, u32, f32)> = Vec::new();
        if let Some(rs) = j.get("results").and_then(|v| v.as_array()) {
            for o in rs {
                let id = o
                    .get("id")
                    .and_then(|v| v.as_str())
                    .or_else(|| o.get("item").and_then(|v| v.as_str()));
                let Some(id) = id else { continue };
                let count = o.get("count").and_then(|v| v.as_u64()).unwrap_or(1) as u32;
                let chance = o.get("chance").and_then(|v| v.as_f64()).unwrap_or(1.0) as f32;
                outs.push((id.to_string(), count.max(1), chance));
            }
        }
        if !outs.is_empty() {
            return Some(Rec { time: time.max(1), outs });
        }
    }
    None
}

const WOODS: [&str; 12] = [
    "oak", "spruce", "birch", "jungle", "acacia", "dark_oak", "mangrove", "cherry", "pale_oak", "crimson", "warped",
    "bamboo",
];

// Sawing: a log becomes its stripped log, a stripped log becomes six planks.
fn builtin_cut(item: &str) -> Option<Rec> {
    let name = item.strip_prefix("minecraft:")?;
    let (stripped, base) = match name.strip_prefix("stripped_") {
        Some(b) => (true, b),
        None => (false, name),
    };
    let mut species = "";
    for sfx in ["_log", "_wood", "_stem", "_hyphae", "_block"] {
        if let Some(s) = base.strip_suffix(sfx) {
            if WOODS.contains(&s) {
                species = s;
                break;
            }
        }
    }
    if species.is_empty() {
        return None;
    }
    if stripped {
        Some(Rec { time: 50, outs: vec![(String::from("minecraft:") + species + "_planks", 6, 1.0)] })
    } else {
        Some(Rec { time: 50, outs: vec![(String::from("minecraft:stripped_") + base, 1, 1.0)] })
    }
}

fn rec_of(time: i32, outs: &[(&str, u32, f32)]) -> Rec {
    Rec { time, outs: outs.iter().map(|o| (o.0.to_string(), o.1, o.2)).collect() }
}

fn builtin(kind: &str, item: &str) -> Option<Rec> {
    match kind {
        "create:milling" => match item {
            "minecraft:wheat" => Some(rec_of(100, &[("create:wheat_flour", 1, 1.0)])),
            "minecraft:bone" => Some(rec_of(100, &[("minecraft:bone_meal", 3, 1.0)])),
            "minecraft:iron_ore" | "minecraft:deepslate_iron_ore" | "minecraft:raw_iron" => {
                Some(rec_of(200, &[("create:crushed_raw_iron", 1, 1.0)]))
            }
            "minecraft:copper_ore" | "minecraft:deepslate_copper_ore" | "minecraft:raw_copper" => {
                Some(rec_of(200, &[("create:crushed_raw_copper", 1, 1.0)]))
            }
            "minecraft:gold_ore" | "minecraft:deepslate_gold_ore" | "minecraft:raw_gold" => {
                Some(rec_of(200, &[("create:crushed_raw_gold", 1, 1.0)]))
            }
            "create:zinc_ore" | "create:deepslate_zinc_ore" | "create:raw_zinc" => {
                Some(rec_of(200, &[("create:crushed_raw_zinc", 1, 1.0)]))
            }
            "minecraft:dandelion" | "minecraft:sunflower" => Some(rec_of(100, &[("minecraft:yellow_dye", 2, 1.0)])),
            "minecraft:poppy" | "minecraft:red_tulip" | "minecraft:rose_bush" => {
                Some(rec_of(100, &[("minecraft:red_dye", 2, 1.0)]))
            }
            "minecraft:blue_orchid" => Some(rec_of(100, &[("minecraft:light_blue_dye", 2, 1.0)])),
            "minecraft:allium" => Some(rec_of(100, &[("minecraft:magenta_dye", 2, 1.0)])),
            "minecraft:azure_bluet" | "minecraft:oxeye_daisy" | "minecraft:white_tulip" => {
                Some(rec_of(100, &[("minecraft:light_gray_dye", 2, 1.0)]))
            }
            "minecraft:orange_tulip" => Some(rec_of(100, &[("minecraft:orange_dye", 2, 1.0)])),
            "minecraft:pink_tulip" | "minecraft:peony" => Some(rec_of(100, &[("minecraft:pink_dye", 2, 1.0)])),
            "minecraft:cornflower" => Some(rec_of(100, &[("minecraft:blue_dye", 2, 1.0)])),
            "minecraft:lily_of_the_valley" => Some(rec_of(100, &[("minecraft:white_dye", 2, 1.0)])),
            "minecraft:sugar_cane" => Some(rec_of(100, &[("minecraft:sugar", 2, 1.0)])),
            "minecraft:coal_ore" | "minecraft:deepslate_coal_ore" => Some(rec_of(150, &[("minecraft:coal", 1, 1.0)])),
            "minecraft:cobblestone" => Some(rec_of(150, &[("minecraft:gravel", 1, 1.0)])),
            "minecraft:gravel" => Some(rec_of(150, &[("minecraft:sand", 1, 1.0)])),
            _ => None,
        },
        "create:crushing" => match item {
            "minecraft:iron_ore" | "minecraft:deepslate_iron_ore" | "minecraft:raw_iron" => {
                Some(rec_of(400, &[("create:crushed_raw_iron", 1, 1.0), ("create:crushed_raw_iron", 1, 0.3)]))
            }
            "minecraft:copper_ore" | "minecraft:deepslate_copper_ore" | "minecraft:raw_copper" => {
                Some(rec_of(400, &[("create:crushed_raw_copper", 1, 1.0), ("create:crushed_raw_copper", 1, 0.3)]))
            }
            "minecraft:gold_ore" | "minecraft:deepslate_gold_ore" | "minecraft:raw_gold" => {
                Some(rec_of(400, &[("create:crushed_raw_gold", 1, 1.0), ("create:crushed_raw_gold", 1, 0.3)]))
            }
            "create:zinc_ore" | "create:deepslate_zinc_ore" | "create:raw_zinc" => {
                Some(rec_of(400, &[("create:crushed_raw_zinc", 1, 1.0), ("create:crushed_raw_zinc", 1, 0.3)]))
            }
            "minecraft:cobblestone" => Some(rec_of(250, &[("minecraft:gravel", 1, 1.0)])),
            _ => None,
        },
        "create:cutting" => builtin_cut(item),
        _ => None,
    }
}

fn recipe_for(game: &Game<'_>, kind: &str, item: &str) -> Option<Rec> {
    custom_rec(game, kind, item).or_else(|| builtin(kind, item))
}

// What a run of the recipe gives for `mult` items put in (each output rolled on its chance).
fn roll_outputs(game: &Game<'_>, pos: [i32; 3], rec: &Rec, mult: u32) -> Vec<(String, u32)> {
    let mut out: Vec<(String, u32)> = Vec::new();
    for (i, o) in rec.outs.iter().enumerate() {
        let mut n = 0u32;
        for k in 0..mult.min(256) {
            if o.2 >= 1.0 || pseudo(game, pos, (i as i32) * 131 + k as i32) < o.2 {
                n += o.1;
            }
        }
        if n == 0 {
            continue;
        }
        let mut found = false;
        for e in out.iter_mut() {
            if e.0 == o.0 {
                e.1 += n;
                found = true;
            }
        }
        if !found {
            out.push((o.0.clone(), n));
        }
    }
    out
}

// ---- item lists kept in a block entity as text: item|count;item|count ----

fn pair_list(n: &Compound, key: &str) -> Vec<(String, u32)> {
    let text = get_text(n, key);
    let mut out = Vec::new();
    for part in text.split(';') {
        let mut f = part.splitn(2, '|');
        let (Some(item), Some(count)) = (f.next(), f.next()) else { continue };
        let Ok(count) = count.parse::<u32>() else { continue };
        if !item.is_empty() && count > 0 {
            out.push((item.to_string(), count));
        }
    }
    out
}

fn pair_store(n: &mut Compound, key: &str, list: &[(String, u32)]) {
    if list.is_empty() {
        n.remove(&JavaString::from(key));
        return;
    }
    let mut text = String::new();
    for (i, e) in list.iter().enumerate() {
        if i > 0 {
            text.push(';');
        }
        text.push_str(&e.0);
        text.push('|');
        text.push_str(&e.1.to_string());
    }
    n.insert(JavaString::from(key), Tag::String(JavaString::from(text.as_str())));
}

// Puts stacks into a list of at most `slots` stacks of 64; false (and no change) when they do not fit.
fn add_all(list: &mut Vec<(String, u32)>, items: &[(String, u32)], slots: usize) -> bool {
    let mut work = list.clone();
    for (item, count) in items {
        let mut left = *count;
        for e in work.iter_mut() {
            if left == 0 {
                break;
            }
            if e.0 == *item && e.1 < 64 {
                let add = (64 - e.1).min(left);
                e.1 += add;
                left -= add;
            }
        }
        while left > 0 {
            if work.len() >= slots {
                return false;
            }
            let add = left.min(64);
            work.push((item.clone(), add));
            left -= add;
        }
    }
    *list = work;
    true
}

fn take_held(game: &mut Game<'_>, n: u32) {
    let left = match game.held() {
        Some(h) => h.count.saturating_sub(n),
        None => return,
    };
    if left == 0 {
        *game.held_mut() = None;
    } else if let Some(h) = game.held_mut() {
        h.count = left;
    }
}

fn give_player(game: &mut Game<'_>, pos: [i32; 3], list: &[(String, u32)]) {
    let at = at_player(game, pos);
    for e in list {
        game.spawn_item(stack_of(&e.0, e.1), at, [0.0, 0.0, 0.0], 0);
    }
}

fn server_side(game: &Game<'_>) -> bool {
    game.serving.is_some() || game.options.dedicated.is_some()
}

// ---- the millstone ----
// A shaft below turns the stone. Items lying on top fall in (one kind at a time, up to 64), one item is
// milled per cycle, and the results wait inside (nine stacks) until a click with an empty hand takes them.

const MILL_SLOTS: usize = 9;

fn mill_tick(game: &mut Game<'_>, pos: [i32; 3], nbt: &mut Compound, speed: f32) -> bool {
    if !server_side(game) {
        return false;
    }
    let mut changed = false;
    let mut input = pair_list(nbt, "mi");
    if ((game.ticks as i64) + i64::from(pos[0]) + i64::from(pos[2])).rem_euclid(4) == 0 {
        let dim = game.dim.id().to_string();
        let (x, y, z) = (f64::from(pos[0]), f64::from(pos[1]), f64::from(pos[2]));
        let found = game.native_item_entities(&dim, [x, y + 0.9, z], [x + 1.0, y + 1.8, z + 1.0]);
        for e in found {
            let name = e.stack.item.to_string();
            if recipe_for(game, "create:milling", &name).is_none() {
                continue;
            }
            let have = input.first().cloned();
            let room = match &have {
                Some((it, c)) => {
                    if *it == name {
                        64u32.saturating_sub(*c)
                    } else {
                        0
                    }
                }
                None => 64,
            };
            if room == 0 {
                continue;
            }
            let take = room.min(e.stack.count);
            let mut rest = e.stack.clone();
            rest.count = e.stack.count - take;
            if game.native_set_item_entity(&dim, e.id, rest) {
                let total = have.map(|v| v.1).unwrap_or(0) + take;
                input = vec![(name, total)];
                changed = true;
            }
        }
    }
    let mut timer = get_int(nbt, "mt", -1);
    if speed.abs() >= 1.0 {
        if let Some((item, count)) = input.first().cloned() {
            match recipe_for(game, "create:milling", &item) {
                Some(rec) => {
                    if timer < 0 {
                        timer = rec.time;
                    }
                    let rate = ((speed.abs() / 16.0) as i32).clamp(1, 512);
                    timer -= rate;
                    if timer <= 0 {
                        let rolled = roll_outputs(game, pos, &rec, 1);
                        let mut outs = pair_list(nbt, "mo");
                        if add_all(&mut outs, &rolled, MILL_SLOTS) {
                            pair_store(nbt, "mo", &outs);
                            if count > 1 {
                                input = vec![(item, count - 1)];
                            } else {
                                input.clear();
                            }
                            timer = -1;
                            changed = true;
                        } else {
                            timer = 1;
                        }
                    }
                }
                None => {
                    timer = -1;
                }
            }
        } else {
            timer = -1;
        }
    }
    put_int(nbt, "mt", timer);
    if changed {
        pair_store(nbt, "mi", &input);
    }
    changed
}

// A click on the millstone: a held stack that can be milled goes in; an empty hand takes the results,
// or, when there are none, the stack waiting to be milled.
fn millstone_click(game: &mut Game<'_>, pos: [i32; 3]) -> bool {
    let held = game.held().cloned();
    if let Some(h) = &held {
        let name = h.item.to_string();
        if h.count > 0 && recipe_for(game, "create:milling", &name).is_some() {
            let count = h.count;
            let took = game
                .native_with_mod_block_entity(pos, move |e| {
                    let have = pair_list(&e.nbt, "mi").first().cloned();
                    let room = match &have {
                        Some((it, c)) => {
                            if *it == name {
                                64u32.saturating_sub(*c)
                            } else {
                                0
                            }
                        }
                        None => 64,
                    };
                    let take = room.min(count);
                    if take == 0 {
                        return 0;
                    }
                    let total = have.map(|v| v.1).unwrap_or(0) + take;
                    pair_store(&mut e.nbt, "mi", &[(name, total)]);
                    take
                })
                .unwrap_or(0);
            if took > 0 {
                game.native_block_entity_sync(pos);
                take_held(game, took);
                return true;
            }
        }
    }
    let outs = game
        .native_with_mod_block_entity(pos, |e| {
            let v = pair_list(&e.nbt, "mo");
            pair_store(&mut e.nbt, "mo", &[]);
            v
        })
        .unwrap_or_default();
    if !outs.is_empty() {
        game.native_block_entity_sync(pos);
        give_player(game, pos, &outs);
        return true;
    }
    if held.is_none() {
        let back = game
            .native_with_mod_block_entity(pos, |e| {
                let v = pair_list(&e.nbt, "mi");
                pair_store(&mut e.nbt, "mi", &[]);
                v
            })
            .unwrap_or_default();
        if !back.is_empty() {
            game.native_block_entity_sync(pos);
            give_player(game, pos, &back);
            return true;
        }
    }
    false
}

// ---- the mechanical saw ----
// A saw facing sideways saws the log in front of it (with a crack); the logs joined to it above and beside
// it fall with it. A saw facing up is a piece of a belt line and cuts what passes over it.

fn is_log(name: &str) -> bool {
    name.ends_with("_log")
        || name.ends_with("_wood")
        || name.ends_with("_stem")
        || name.ends_with("_hyphae")
        || name == "minecraft:bamboo_block"
}

fn crack_clear(game: &mut Game<'_>, pos: [i32; 3], nbt: &mut Compound) {
    let was = [get_int(nbt, "bx", i32::MIN), get_int(nbt, "by", i32::MIN), get_int(nbt, "bz", i32::MIN)];
    if get_int(nbt, "bp", 0) != 0 && was[0] != i32::MIN {
        game.destroy_block_progress(drill_id(pos), was, -1);
    }
    put_int(nbt, "bp", 0);
    put_int(nbt, "bt", 0);
}

fn saw_tree(game: &mut Game<'_>, pos: [i32; 3], nbt: &mut Compound, target: [i32; 3], speed: f32) {
    let state = game.world.block(target[0], target[1], target[2]);
    let facts = game.res.facts().get(state).clone();
    let name = facts.name.to_string();
    if !is_log(&name) {
        crack_clear(game, pos, nbt);
        return;
    }
    let was = [get_int(nbt, "bx", i32::MIN), get_int(nbt, "by", i32::MIN), get_int(nbt, "bz", i32::MIN)];
    if was != target {
        put_int(nbt, "bx", target[0]);
        put_int(nbt, "by", target[1]);
        put_int(nbt, "bz", target[2]);
        put_int(nbt, "bp", 0);
        put_int(nbt, "bt", 0);
    }
    let hardness = facts.hardness.max(0.05);
    let break_speed = (speed.abs() / 100.0).clamp(1.0 / 128.0, 16.0);
    let mut wait = get_int(nbt, "bt", 0) - 1;
    let mut progress = get_int(nbt, "bp", 0);
    let mut stepped = false;
    if wait <= 0 {
        let step = ((break_speed / hardness) as i32).clamp(1, (10 - progress).max(1));
        progress += step;
        wait = ((hardness / break_speed) as i32).max(2);
        stepped = true;
    }
    put_int(nbt, "bt", wait);
    put_int(nbt, "bp", progress);
    let id = drill_id(pos);
    if stepped {
        // the wood hit sound with every crack stage, and the saw's own cutting sound
        let hit = facts.sounds.hit.to_string();
        block_sfx(game, &hit, target, 0.25, 1.0);
        sfx(game, "create:saw_activate_wood", target, 0.2, 1.1);
    }
    if progress < 10 {
        game.destroy_block_progress(id, target, progress.clamp(1, 10) - 1);
        return;
    }
    let brk = facts.sounds.break_sound.to_string();
    block_sfx(game, &brk, target, 1.0, 0.8);
    put_int(nbt, "bp", 0);
    put_int(nbt, "bt", 0);
    game.destroy_block_progress(id, target, -1);
    let order = tree_blocks(game, target);
    let dim = game.dim.id().to_string();
    for (n, p) in order.into_iter().enumerate() {
        let st = game.world.block(p[0], p[1], p[2]);
        let drops = game.block_loot_at(p, st, None);
        if game.native_set_block(&dim, p, BlockStateId(0), 3) {
            // the bits fly off the logs and a few of the leaves, not off every one of hundreds
            if n < 40 || n % 8 == 0 {
                game.destroy_particles(p, st);
            }
            for d in drops {
                if &*d.item != "minecraft:air" {
                    game.pop_resource(p, d);
                }
            }
        }
    }
}

fn spray(game: &mut Game<'_>, at: [f64; 3], item: Option<&str>, count: u32) {
    if !game.native_window() {
        return;
    }
    let options = match item {
        Some(i) => game.item_particle(&stack_of(i, 1)),
        None => horizon_client::particles::ParticleOptions::simple(horizon_client::particles::ParticleType::Smoke),
    };
    let cell = [at[0].floor() as i32, at[1].floor() as i32, at[2].floor() as i32];
    for k in 0..count as i32 {
        let a = f64::from(pseudo(game, cell, k * 7 + 1)) - 0.5;
        let b = f64::from(pseudo(game, cell, k * 7 + 2)) - 0.5;
        let c = f64::from(pseudo(game, cell, k * 7 + 3)) - 0.5;
        let d = f64::from(pseudo(game, cell, k * 7 + 4)) - 0.5;
        let e = f64::from(pseudo(game, cell, k * 7 + 5)) - 0.5;
        let pos = [at[0] + a * 0.5, at[1] + b * 0.2, at[2] + c * 0.5];
        let vel = [d * 0.12, 0.05 + e * 0.05, c * 0.12];
        game.particles.add_with(&options, pos, vel, true, true);
    }
}

// A steady little random number from two ints (no game clock in it).
fn hash01(a: i32, b: i32) -> f32 {
    let mut h = (a as u32).wrapping_mul(0x9E37_79B1) ^ (b as u32).wrapping_mul(0x85EB_CA6B);
    h ^= h >> 15;
    h = h.wrapping_mul(0x2C1B_3C6D);
    h ^= h >> 12;
    (h & 0xFFFF) as f32 / 65536.0
}

// Small flying bits of an item, drawn again each frame as tiny items thrown up from `base` that arc and fall:
// the effect of a machine working. It is drawn with the machine, so it shows wherever the machine does.
fn crumbs(game: &Game<'_>, draw: &mut BlockEntityDraw, item: &str, base: [f32; 3], count: i32, seed: i32) {
    let stack = stack_of(item, 1);
    let now = draw.game_time as f64 + f64::from(draw.partial);
    for i in 0..count {
        let life = 14.0 + 10.0 * f64::from(hash01(seed, i * 5 + 1));
        let offset = f64::from(hash01(seed, i * 5 + 2)) * life;
        let t = (((now + offset) % life) / 20.0) as f32;
        let vx = (hash01(seed, i * 5 + 3) - 0.5) * 1.2;
        let vz = (hash01(seed, i * 5 + 4) - 0.5) * 1.2;
        let vy = 1.0 + hash01(seed, i * 5 + 5);
        draw.push();
        draw.translate([base[0] + vx * t, base[1] + vy * t - 4.5 * t * t, base[2] + vz * t]);
        draw.scale([0.22, 0.22, 0.22]);
        game.native_draw_item(draw, &stack, DisplayContext::Ground, None, seed ^ i);
        draw.pop();
    }
}

// The gap between two crushing wheels as seen from the lower one (blocks only, for the drawing).
fn crusher_gap_view(game: &Game<'_>, pos: [i32; 3], axis: usize) -> Option<[i32; 3]> {
    for a in [0usize, 2usize] {
        if a == axis {
            continue;
        }
        let mut p = pos;
        p[a] += 2;
        if game.native_block(p) == "create:crushing_wheel" {
            let mut g = pos;
            g[a] += 1;
            return Some(g);
        }
    }
    None
}

// Machines being drawn that are working, with the state the server sent: in single player the block entities
// tick in the server game but are seen in the window game, so the drawing hands what to show over to the
// window game's own tick (client_tick), which runs on the game that can show particles and cracks.
static FX: Mutex<Vec<([i32; 3], Compound)>> = Mutex::new(Vec::new());
// The last strike counter of each press the window game has seen (so a strike shows its particles once).
static PRESS_SEEN: Mutex<Vec<([i32; 3], i32)>> = Mutex::new(Vec::new());

fn fx_register(pos: [i32; 3], nbt: &Compound) {
    if let Ok(mut g) = FX.lock() {
        if g.len() < 96 && !g.iter().any(|e| e.0 == pos) {
            g.push((pos, nbt.clone()));
        }
    }
}

fn fx_tick(game: &mut Game<'_>) {
    let list = match FX.lock() {
        Ok(mut g) => std::mem::take(&mut *g),
        Err(_) => return,
    };
    for (pos, nbt) in list.iter() {
        client_fx(game, *pos, nbt);
    }
}

// What the player sees of the millstone, the saw and the crushing wheels: item particles while they work and
// the crack on the log the saw is cutting. It runs in the window game from what the server sends over, so the
// machines show it whichever game does the work.
// The vanilla crack, shown in the window game (the server game's own is not seen there): `want` is the block and
// the stage 1 to 10, or none.
static WIN_CRACKS: Mutex<Option<HashMap<i32, ([i32; 3], i32)>>> = Mutex::new(None);

fn win_crack(game: &mut Game<'_>, id: i32, want: Option<([i32; 3], i32)>) {
    let Ok(mut g) = WIN_CRACKS.lock() else { return };
    let map = g.get_or_insert_with(HashMap::new);
    let have = map.get(&id).copied();
    if have == want {
        return;
    }
    if let Some((t, _)) = have {
        if want.map(|w| w.0) != Some(t) {
            game.destroy_block_progress(id, t, -1);
        }
    }
    match want {
        Some((t, stage)) => {
            game.destroy_block_progress(id, t, stage.clamp(1, 10) - 1);
            map.insert(id, (t, stage));
        }
        None => {
            map.remove(&id);
        }
    }
}

fn window_cracks(game: &mut Game<'_>, pos: [i32; 3], name: &str, nbt: &Compound) {
    if name == "create:mechanical_drill" || name == "create:mechanical_saw" {
        let bp = get_int(nbt, "bp", 0);
        let running = get_f32(nbt, "speed").abs() >= 1.0;
        let want = if bp > 0 && running {
            Some(([get_int(nbt, "bx", pos[0]), get_int(nbt, "by", pos[1]), get_int(nbt, "bz", pos[2])], bp))
        } else {
            None
        };
        win_crack(game, drill_id(pos), want);
    } else if name == "create:mechanical_bearing" || name == "create:windmill_bearing" {
        let crk = if get_int(nbt, "run", 0) == 1 { get_text(nbt, "crk") } else { String::new() };
        let list: Vec<([i32; 3], i32)> = crk
            .split(';')
            .filter_map(|part| {
                let n: Vec<i32> = part.split(',').filter_map(|v| v.parse::<i32>().ok()).collect();
                if n.len() == 4 {
                    Some(([n[0], n[1], n[2]], n[3]))
                } else {
                    None
                }
            })
            .collect();
        for k in 0..8usize {
            let id = drill_id([pos[0], pos[1] + (k as i32) * 7919 + 3, pos[2]]);
            win_crack(game, id, list.get(k).copied());
        }
    }
}

// SpoutBlockEntity: while the stream runs (the first 12 of its 20 ticks) a drop falls from the nozzle every tick
// (spawnProcessingParticles), and when the item is filled a splash of 20 bursts up where the stream lands
// (spawnSplash). The window game keeps when it first saw the spout working, since the server's clock is not its own.
static SPOUT_FX: Mutex<Option<HashMap<[i32; 3], (i64, bool)>>> = Mutex::new(None);
// the last fluid amount seen in each spout and when it last dropped by about a bucket (that is a fill)
static SPOUT_FA: Mutex<Option<HashMap<[i32; 3], (i32, i64)>>> = Mutex::new(None);
// what the spout's drawing keeps: when it saw the spout start working, the last fluid amount, when it last saw a fill
static SPOUT_ANIM: Mutex<Option<HashMap<[i32; 3], (f32, i32, f32)>>> = Mutex::new(None);

#[allow(dead_code)]
fn spout_fill_time(pos: [i32; 3]) -> Option<i64> {
    SPOUT_FA.lock().ok().and_then(|g| g.as_ref().and_then(|m| m.get(&pos).map(|e| e.1)))
}

fn spout_fx(game: &mut Game<'_>, pos: [i32; 3], nbt: &Compound) {
    use horizon_client::particles::{ParticleOptions, ParticleType};
    if !game.native_window() {
        return;
    }
    let now = game.ticks as i64;
    let working = get_int(nbt, "sw", 0) == 1;
    // A drop of the fluid level by a bucket is a fill whether or not the "working" flag reached this game: the
    // splash and the falling drops are made from it too.
    let fa = get_int(nbt, "fa", 0);
    let mut filled_now = false;
    let mut since_fill = i64::MAX;
    if let Ok(mut g) = SPOUT_FA.lock() {
        let e = g.get_or_insert_with(HashMap::new).entry(pos).or_insert((fa, -1000));
        if fa + 500 <= e.0 {
            e.1 = now;
            filled_now = true;
        }
        e.0 = fa;
        since_fill = now - e.1;
    }
    if !working {
        use horizon_client::particles::{ParticleOptions, ParticleType};
        let options = ParticleOptions::simple(ParticleType::Splash);
        let (x, y, z) = (f64::from(pos[0]), f64::from(pos[1]), f64::from(pos[2]));
        if filled_now {
            for k in 0..20 {
                let r = |salt: i32| (f64::from(pseudo(game, pos, k * 5 + salt)) - 0.5) * 0.25;
                let vel = [r(1), r(2).abs(), r(3)];
                game.particles.add_with(&options, [x + 0.5, y - 1.1875, z + 0.5], vel, true, true);
            }
        }
        if (0..=12).contains(&since_fill) {
            game.particles.add_with(&options, [x + 0.5, y, z + 0.5], [0.0, -0.1, 0.0], true, true);
        }
    }
    let (start, splashed) = {
        let Ok(mut g) = SPOUT_FX.lock() else { return };
        let map = g.get_or_insert_with(HashMap::new);
        if !working {
            map.remove(&pos);
            return;
        }
        *map.entry(pos).or_insert((now, false))
    };
    let kind = match get_text(nbt, "sf").as_str() {
        "lava" => ParticleType::Flame,
        "" => return,
        _ => ParticleType::Splash,
    };
    let options = ParticleOptions::simple(kind);
    let (x, y, z) = (f64::from(pos[0]), f64::from(pos[1]), f64::from(pos[2]));
    if now - start <= 12 {
        game.particles.add_with(&options, [x + 0.5, y, z + 0.5], [0.0, -0.1, 0.0], true, true);
    }
    if get_int(nbt, "sd", 0) == 1 && !splashed {
        for k in 0..20 {
            let r = |salt: i32| (f64::from(pseudo(game, pos, k * 5 + salt)) - 0.5) * 0.25;
            let vel = [r(1), r(2).abs(), r(3)];
            game.particles.add_with(&options, [x + 0.5, y - 1.1875, z + 0.5], vel, true, true);
        }
        if let Ok(mut g) = SPOUT_FX.lock() {
            if let Some(e) = g.get_or_insert_with(HashMap::new).get_mut(&pos) {
                e.1 = true;
            }
        }
    }
}

fn client_fx(game: &mut Game<'_>, pos: [i32; 3], nbt: &Compound) {
    let name = game.native_block(pos);
    window_cracks(game, pos, &name, nbt);
    if name == "create:spout" {
        spout_fx(game, pos, nbt);
        return;
    }
    if name != "create:millstone"
        && name != "create:mechanical_saw"
        && name != "create:crushing_wheel"
        && name != "create:mechanical_mixer"
        && name != "create:mechanical_press"
        && name != "create:mechanical_drill"
    {
        return;
    }
    let speed = get_f32(nbt, "speed");
    if speed.abs() < 1.0 {
        return;
    }
    let phase = (game.ticks as i64 + i64::from(pos[0]) + i64::from(pos[2])).rem_euclid(3);
    let (x, y, z) = (f64::from(pos[0]), f64::from(pos[1]), f64::from(pos[2]));
    // the sound goes with the particles, a little less often (about every 12 ticks per machine)
    let beat = (game.ticks as i64 + i64::from(pos[0]) * 5 + i64::from(pos[2]) * 3).rem_euclid(12) == 0;
    let pick = (hash01(game.ticks as i32, pos[0] ^ pos[2]) * 3.0) as i32 + 1;
    let pitch = 0.85 + 0.3 * hash01(pos[1], game.ticks as i32);
    if name == "create:mechanical_press" {
        // each strike on an item (the counter "ph" went up) throws bits of it up from the belt or depot
        let count = get_int(nbt, "ph", 0);
        let seen = match PRESS_SEEN.lock() {
            Ok(mut g) => {
                let at = g.iter().position(|e| e.0 == pos);
                match at {
                    Some(i) => std::mem::replace(&mut g[i].1, count),
                    None => {
                        if g.len() < 96 {
                            g.push((pos, count));
                        }
                        count
                    }
                }
            }
            Err(_) => count,
        };
        if count != seen {
            let item = get_text(nbt, "pi");
            let depth = get_int(nbt, "pd", 1);
            if !item.is_empty() {
                spray(game, [x + 0.5, y - f64::from(depth) + 0.95, z + 0.5], Some(&item), 8);
            }
        }
        return;
    }
    if name == "create:mechanical_mixer" {
        // splashes in the basin below while the run goes, with the mixing sound
        if get_f32(nbt, "mp") > 0.0 {
            if phase == 0 {
                let at = [x + 0.5, y - 1.25, z + 0.5];
                puff(game, horizon_client::particles::ParticleType::Splash, at);
            }
            if beat {
                sfx(game, "create:mixing", [pos[0], pos[1] - 2, pos[2]], 0.35, pitch);
            }
            // spillParticle: bits of each ingredient swirl up out of the basin, turned the way the mixer turns
            let turn = if speed > 0.0 { 25.0f64 } else { -25.0 };
            let names = get_text(nbt, "mq");
            for (k, item) in names.split(';').filter(|n| !n.is_empty()).take(6).enumerate() {
                let k = k as i32;
                let angle = (f64::from(pseudo(game, pos, k * 11 + 1)) * 360.0).to_radians();
                let off = [0.25 * angle.sin(), 0.25 * angle.cos()];
                let t = turn.to_radians();
                let moved = [off[0] * t.cos() + off[1] * t.sin(), -off[0] * t.sin() + off[1] * t.cos()];
                let jit = |salt: i32| (f64::from(pseudo(game, pos, k * 11 + salt)) - 0.5) * 2.0 * 0.0078125;
                let vel = [moved[0] - off[0] + jit(2), 0.25 + jit(3), moved[1] - off[1] + jit(4)];
                let opts = game.item_particle(&stack_of(item, 1));
                game.particles.add_with(&opts, [x + 0.5 + off[0], y - 1.25, z + 0.5 + off[1]], vel, true, true);
            }
        }
    } else if name == "create:millstone" {
        if phase == 0 {
            if let Some((item, _)) = pair_list(nbt, "mi").first() {
                spray(game, [x + 0.5, y + 1.0, z + 0.5], Some(item), 3);
                if beat {
                    sfx(game, &format!("create:crushing_{pick}"), pos, 0.3, pitch);
                }
            }
        }
    } else if name == "create:mechanical_saw" {
        if phase == 0 {
            if let Some((item, _)) = pair_list(nbt, "si").first() {
                spray(game, [x + 0.5, y + 1.05, z + 0.5], Some(item), 3);
                if beat {
                    sfx(game, "create:saw_activate_wood", pos, 0.2, pitch);
                }
            }
        }
        let bp = get_int(nbt, "bp", 0);
        if bp > 0 {
            let target = [get_int(nbt, "bx", pos[0]), get_int(nbt, "by", pos[1]), get_int(nbt, "bz", pos[2])];
            if phase == 0 {
                let log = game.native_block(target);
                spray(game, [f64::from(target[0]) + 0.5, f64::from(target[1]) + 0.5, f64::from(target[2]) + 0.5], Some(&log), 4);
            }
        }
    } else if name == "create:mechanical_drill" {
        if get_int(nbt, "bp", 0) > 0 && phase == 0 {
            let target = [get_int(nbt, "bx", pos[0]), get_int(nbt, "by", pos[1]), get_int(nbt, "bz", pos[2])];
            let hit = game.native_block(target);
            spray(game, [f64::from(target[0]) + 0.5, f64::from(target[1]) + 0.5, f64::from(target[2]) + 0.5], Some(&hit), 4);
        }
    } else if phase == 0 {
        if let Some((item, _, _)) = triple_list(nbt, "cq").first() {
            if let Some(me) = node_at(game, pos) {
                if let Some(g) = crusher_gap_view(game, pos, me.axis) {
                    spray(game, [f64::from(g[0]) + 0.5, f64::from(g[1]) + 1.0, f64::from(g[2]) + 0.5], Some(item), 3);
                    if beat {
                        sfx(game, &format!("create:crushing_{pick}"), g, 0.4, pitch);
                    }
                }
            }
        }
    }
}

// Puts a stack on a belt piece (a free spot) or a free depot; false when there is neither.
fn put_on(game: &mut Game<'_>, target: [i32; 3], item: &str, count: u32) -> bool {
    if let Some(items) = belt_items_at(game, target) {
        let Some(spot) = belt_free_spot(&items) else { return false };
        let mut next = items;
        next.push(BeltItem { item: item.to_string(), count, p: spot, moving: false, pt: 0, pm: 0 });
        let _ = game.native_with_mod_block_entity(target, move |e| belt_store(&mut e.nbt, &next));
        game.native_block_entity_sync(target);
        return true;
    }
    if let Some(None) = depot_at(game, target) {
        depot_set(game, target, Some((item.to_string(), count)));
        return true;
    }
    false
}

// Puts a stack on a belt piece (a free spot), on a free depot, or out into the air; false when it is full.
fn saw_eject(game: &mut Game<'_>, pos: [i32; 3], m: [i32; 3], item: &str, count: u32) -> bool {
    let target = add3(pos, m);
    if let Some(items) = belt_items_at(game, target) {
        let Some(spot) = belt_free_spot(&items) else { return false };
        let mut next = items;
        next.push(BeltItem { item: item.to_string(), count, p: spot, moving: false, pt: 0, pm: 0 });
        let _ = game.native_with_mod_block_entity(target, move |e| belt_store(&mut e.nbt, &next));
        game.native_block_entity_sync(target);
        return true;
    }
    match depot_at(game, target) {
        Some(None) => {
            depot_set(game, target, Some((item.to_string(), count)));
            return true;
        }
        Some(Some(_)) => return false,
        None => {}
    }
    let at = [
        f64::from(pos[0]) + 0.5 + f64::from(m[0]) * 0.7,
        f64::from(pos[1]) + 1.0,
        f64::from(pos[2]) + 0.5 + f64::from(m[2]) * 0.7,
    ];
    game.spawn_item(stack_of(item, count), at, [f64::from(m[0]) * 0.12, 0.1, f64::from(m[2]) * 0.12], 10);
    true
}

// A belt hands an item to a saw that faces up and is empty.
fn saw_accept(game: &mut Game<'_>, p: [i32; 3], item: &BeltItem) -> bool {
    let name = item.item.clone();
    let count = item.count;
    let ok = game
        .native_with_mod_block_entity(p, move |e| {
            if !pair_list(&e.nbt, "si").is_empty() || !pair_list(&e.nbt, "so").is_empty() {
                return false;
            }
            pair_store(&mut e.nbt, "si", &[(name, count)]);
            put_int(&mut e.nbt, "st", -1);
            true
        })
        .unwrap_or(false);
    if ok {
        game.native_block_entity_sync(p);
    }
    ok
}

// A saw facing up works as in Create: it is a piece of a belt line. Items lying on it or handed over by a
// belt are cut while the saw turns and leave the other side (the way the saw turns decides which side).
fn saw_top(game: &mut Game<'_>, pos: [i32; 3], nbt: &mut Compound, me: &Node, speed: f32) -> bool {
    let mut changed = false;
    let mut input = pair_list(nbt, "si");
    let mut outs = pair_list(nbt, "so");
    let phase = (game.ticks as i64 + i64::from(pos[0]) + i64::from(pos[2])).rem_euclid(4);
    if input.is_empty() && outs.is_empty() && phase == 0 {
        let dim = game.dim.id().to_string();
        let (x, y, z) = (f64::from(pos[0]), f64::from(pos[1]), f64::from(pos[2]));
        let found = game.native_item_entities(&dim, [x, y + 0.9, z], [x + 1.0, y + 1.8, z + 1.0]);
        if let Some(e) = found.into_iter().next() {
            let mut gone = e.stack.clone();
            gone.count = 0;
            if game.native_set_item_entity(&dim, e.id, gone) {
                input = vec![(e.stack.item.to_string(), e.stack.count)];
                put_int(nbt, "st", -1);
                changed = true;
            }
        }
    }
    let off = if speed < 0.0 { -1 } else { 1 };
    let mdir = if me.first { [0, 0, -off] } else { [off, 0, 0] };
    if speed.abs() >= 1.0 {
        if let Some((item, count)) = outs.first().cloned() {
            let chunk = count.min(64);
            if saw_eject(game, pos, mdir, &item, chunk) {
                if count > chunk {
                    outs[0].1 = count - chunk;
                } else {
                    outs.remove(0);
                }
                changed = true;
            }
        }
    }
    let mut timer = get_int(nbt, "st", -1);
    if outs.is_empty() && speed.abs() >= 1.0 {
        if let Some((item, count)) = input.first().cloned() {
            let rec = recipe_for(game, "create:cutting", &item);
            if timer < 0 {
                timer = rec.as_ref().map(|r| r.time).unwrap_or(10);
                put_int(nbt, "sm", timer.max(1));
            }
            timer -= ((speed.abs() / 16.0) as i32).clamp(1, 512);
            if phase % 2 == 0 {
                let total = get_int(nbt, "sm", 1).max(1);
                put_int(nbt, "sp", (100 * (total - timer.max(0)) / total).clamp(0, 100));
                changed = true;
            }
            if timer <= 0 {
                outs = match &rec {
                    Some(r) => roll_outputs(game, pos, r, count),
                    None => vec![(item, count)],
                };
                input.clear();
                timer = -1;
                put_int(nbt, "sp", 0);
                changed = true;
            }
        } else {
            timer = -1;
        }
    }
    put_int(nbt, "st", timer);
    if changed {
        pair_store(nbt, "si", &input);
        pair_store(nbt, "so", &outs);
    }
    changed
}

fn saw_tick(game: &mut Game<'_>, pos: [i32; 3], nbt: &mut Compound, me: &Node, speed: f32) -> bool {
    if !server_side(game) {
        return false;
    }
    if me.front[1] > 0 {
        return saw_top(game, pos, nbt, me, speed);
    }
    if me.front[1] < 0 || speed.abs() < 1.0 {
        crack_clear(game, pos, nbt);
        return false;
    }
    let target = [pos[0] + me.front[0], pos[1] + me.front[1], pos[2] + me.front[2]];
    let before = get_int(nbt, "bp", 0);
    saw_tree(game, pos, nbt, target, speed);
    get_int(nbt, "bp", 0) != before
}

// ---- the crushing wheels ----
// Two wheels with one block between them, turning against each other, crush the items that fall into the
// gap (the wheel with the smaller coordinate runs the pair). Crushed items wait in the wheel for the
// recipe time, then the results drop out below the gap. The queue is text: item|count|time left.

fn triple_list(n: &Compound, key: &str) -> Vec<(String, u32, f32)> {
    let text = get_text(n, key);
    let mut out = Vec::new();
    for part in text.split(';') {
        let mut f = part.splitn(3, '|');
        let (Some(item), Some(count), Some(left)) = (f.next(), f.next(), f.next()) else { continue };
        let (Ok(count), Ok(left)) = (count.parse::<u32>(), left.parse::<f32>()) else { continue };
        if !item.is_empty() && count > 0 {
            out.push((item.to_string(), count, left));
        }
    }
    out
}

fn triple_store(n: &mut Compound, key: &str, list: &[(String, u32, f32)]) {
    if list.is_empty() {
        n.remove(&JavaString::from(key));
        return;
    }
    let mut text = String::new();
    for (i, e) in list.iter().enumerate() {
        if i > 0 {
            text.push(';');
        }
        text.push_str(&e.0);
        text.push('|');
        text.push_str(&e.1.to_string());
        text.push('|');
        text.push_str(&e.2.to_string());
    }
    n.insert(JavaString::from(key), Tag::String(JavaString::from(text.as_str())));
}

// The wheel two blocks away across a gap (horizontal only): the gap block, the gap axis and the speed of the
// other wheel. Only the wheel with the smaller coordinate looks forward; info looks both ways.
fn crusher_gap(game: &mut Game<'_>, pos: [i32; 3], me: &Node) -> Option<([i32; 3], usize, f32)> {
    for a in [0usize, 2usize] {
        if a == me.axis {
            continue;
        }
        let mut p = pos;
        p[a] += 2;
        if game.native_block(p) != "create:crushing_wheel" {
            continue;
        }
        let Some(nb) = node_at(game, p) else { continue };
        if nb.axis != me.axis {
            continue;
        }
        let Some(r) = read_neighbour(game, p) else { continue };
        let mut g = pos;
        g[a] += 1;
        return Some((g, a, r.speed));
    }
    None
}

// What a click on a crushing wheel says about its pair.
fn crusher_info(game: &mut Game<'_>, pos: [i32; 3]) {
    let Some(me) = node_at(game, pos) else { return };
    let mine = game.native_with_mod_block_entity(pos, |e| get_f32(&e.nbt, "speed")).unwrap_or(0.0);
    let mut seen: Option<f32> = None;
    for a in [0usize, 2usize] {
        if a == me.axis {
            continue;
        }
        for sgn in [-2, 2] {
            let mut p = pos;
            p[a] += sgn;
            if game.native_block(p) != "create:crushing_wheel" {
                continue;
            }
            let Some(nb) = node_at(game, p) else { continue };
            if nb.axis != me.axis {
                continue;
            }
            if let Some(r) = read_neighbour(game, p) {
                seen = Some(r.speed);
            }
        }
    }
    let text = match seen {
        None => "no wheel two blocks away on the same axis",
        Some(other) => {
            if other * mine < 0.0 {
                "pair ready: drop items into the gap"
            } else {
                "the wheels turn the same way: reverse one of them"
            }
        }
    };
    let s = sect();
    let line = s.clone() + "7Crushing Wheel: " + &s + "f" + text;
    game.native_chat(&line);
}

// The gap of a working pair of wheels that this belt piece runs through: the gap block is at the height of the
// belt piece or one above it. Only a pair turning against each other counts.
fn crusher_gap_of_belt(game: &mut Game<'_>, pos: [i32; 3]) -> Option<[i32; 3]> {
    for base in [pos, [pos[0], pos[1] + 1, pos[2]]] {
        for a in [0usize, 2usize] {
            let mut lo = base;
            lo[a] -= 1;
            let mut hi = base;
            hi[a] += 1;
            if game.native_block(lo) != "create:crushing_wheel" || game.native_block(hi) != "create:crushing_wheel" {
                continue;
            }
            let (Some(l), Some(h)) = (read_neighbour(game, lo), read_neighbour(game, hi)) else { continue };
            if l.speed.abs() >= 1.0 && h.speed.abs() >= 1.0 && l.speed * h.speed < 0.0 {
                return Some(base);
            }
        }
    }
    None
}

// Whether the wheel pair at this gap block is still busy with a stack.
fn crusher_busy(game: &mut Game<'_>, g: [i32; 3]) -> bool {
    for a in [0usize, 2usize] {
        let mut lo = g;
        lo[a] -= 1;
        let mut hi = g;
        hi[a] += 1;
        if game.native_block(lo) == "create:crushing_wheel" && game.native_block(hi) == "create:crushing_wheel" {
            return game.native_with_mod_block_entity(lo, |e| !triple_list(&e.nbt, "cq").is_empty()).unwrap_or(false);
        }
    }
    false
}

// A belt ending at the gap between two wheels hands the item to the wheel pair.
fn crusher_accept(game: &mut Game<'_>, next: [i32; 3], item: &BeltItem) -> bool {
    for a in [0usize, 2usize] {
        let mut lo = next;
        lo[a] -= 1;
        let mut hi = next;
        hi[a] += 1;
        if game.native_block(lo) != "create:crushing_wheel" || game.native_block(hi) != "create:crushing_wheel" {
            continue;
        }
        let Some(rec) = recipe_for(game, "create:crushing", &item.item) else { return false };
        let name = item.item.clone();
        let count = item.count;
        let time = rec.time as f32;
        return game
            .native_with_mod_block_entity(lo, move |e| {
                if !triple_list(&e.nbt, "cq").is_empty() {
                    return false;
                }
                triple_store(&mut e.nbt, "cq", &[(name, count, time)]);
                true
            })
            .unwrap_or(false);
    }
    false
}

fn crush_tick(game: &mut Game<'_>, pos: [i32; 3], nbt: &mut Compound, me: &Node, speed: f32) -> bool {
    if !server_side(game) {
        return false;
    }
    let mut queue = triple_list(nbt, "cq");
    let mut changed = false;
    let found_gap = crusher_gap(game, pos, me);
    let mut gap: Option<([i32; 3], usize)> = None;
    if let Some((g, a, other)) = found_gap {
        if other * speed < 0.0 {
            gap = Some((g, a));
        }
    }
    let running = speed.abs() >= 1.0 && gap.is_some();
    if let (true, Some((g, a))) = (running, gap) {
        let dim = game.dim.id().to_string();
        let mut lo = [f64::from(g[0]), f64::from(g[1]), f64::from(g[2])];
        let mut hi = [lo[0] + 1.0, lo[1] + 2.0, lo[2] + 1.0];
        lo[a] -= 0.25;
        hi[a] += 0.25;
        if queue.is_empty() {
            // a belt running through the gap (or just under it) feeds the wheels with the first stack it carries
            // that can be crushed
            for bp in [g, [g[0], g[1] - 1, g[2]]] {
                if !queue.is_empty() {
                    break;
                }
                let Some(items) = belt_items_at(game, bp) else { continue };
                let mut hit: Option<usize> = None;
                for (i, b) in items.iter().enumerate() {
                    if recipe_for(game, "create:crushing", &b.item).is_some() {
                        hit = Some(i);
                        break;
                    }
                }
                if let Some(i) = hit {
                    let mut rest = items.clone();
                    let taken = rest.remove(i);
                    let time = recipe_for(game, "create:crushing", &taken.item).map(|r| r.time).unwrap_or(100);
                    let _ = game.native_with_mod_block_entity(bp, move |e| belt_store(&mut e.nbt, &rest));
                    game.native_block_entity_sync(bp);
                    queue.push((taken.item.clone(), taken.count, time as f32));
                    changed = true;
                }
            }
        }
        if queue.is_empty() {
            let found = game.native_item_entities(&dim, lo, hi);
            for e in found {
                if !queue.is_empty() {
                    break;
                }
                let name = e.stack.item.to_string();
                let Some(rec) = recipe_for(game, "create:crushing", &name) else { continue };
                let mut gone = e.stack.clone();
                gone.count = 0;
                if game.native_set_item_entity(&dim, e.id, gone) {
                    queue.push((name.clone(), e.stack.count, rec.time as f32));
                    changed = true;
                    spray(game, [f64::from(g[0]) + 0.5, f64::from(g[1]) + 0.8, f64::from(g[2]) + 0.5], Some(&name), 6);
                }
            }
        }
        let rate = (speed.abs() / 50.0).clamp(1.0, 512.0);
        let mut keep: Vec<(String, u32, f32)> = Vec::new();
        for (item, count, left) in queue.drain(..) {
            let left = left - rate;
            if left > 0.0 {
                keep.push((item, count, left));
                continue;
            }
            if let Some(rec) = recipe_for(game, "create:crushing", &item) {
                let outs = roll_outputs(game, g, &rec, count);
                let at = [f64::from(g[0]) + 0.5, f64::from(g[1]) + 0.2, f64::from(g[2]) + 0.5];
                sfx(game, "create:crushing_2", g, 0.5, 1.0);
                for o in outs {
                    spray(game, at, Some(&o.0), 6);
                    let n = o.1.min(99);
                    if !put_on(game, g, &o.0, n) && !put_on(game, [g[0], g[1] - 1, g[2]], &o.0, n) {
                        game.spawn_item(stack_of(&o.0, n), at, [0.0, -0.1, 0.0], 10);
                    }
                }
            }
            changed = true;
        }
        queue = keep;
    }
    triple_store(nbt, "cq", &queue);
    changed
}

// ---- the mechanical crafter ----
// Crafters side by side on one wall, all facing the same way, form a grid. Each holds one stack and points
// at the next one; a crafter that points at nothing is the last one and puts the result out in its
// direction. Directions are as seen from the front: up, down, left, right. When every crafter of a group
// holds something, the group is turning and the items make a recipe, one of each is used up and the result
// comes out. Click with the wrench to turn the pointing; click with an item to fill, with an empty hand to
// empty.

const POINTS: [&str; 4] = ["up", "right", "down", "left"];

fn right_vec(front: [i32; 3]) -> [i32; 3] {
    [front[2], 0, -front[0]]
}

fn point_vec(front: [i32; 3], pointing: &str) -> [i32; 3] {
    match pointing {
        "down" => [0, -1, 0],
        "right" => right_vec(front),
        "left" => neg(right_vec(front)),
        _ => [0, 1, 0],
    }
}

// The facing and the pointing direction of the crafter at `p`.
fn crafter_at(game: &Game<'_>, p: [i32; 3]) -> Option<([i32; 3], [i32; 3])> {
    if game.native_block(p) != "create:mechanical_crafter" {
        return None;
    }
    let front = parse_dir(&game.native_block_property(p, "facing")?)?;
    let pointing = game.native_block_property(p, "pointing")?;
    Some((front, point_vec(front, &pointing)))
}

fn crafter_result(game: &Game<'_>, cells: &[Option<String>], w: usize, h: usize) -> Option<ItemStack> {
    for r in game.native_recipes_of_type("create:mechanical_crafting") {
        let j: &serde_json::Value = &r.json;
        let Some(rows) = j.get("pattern").and_then(|v| v.as_array()) else { continue };
        let Some(key) = j.get("key").and_then(|v| v.as_object()) else { continue };
        if rows.len() != h {
            continue;
        }
        for mirror in [false, true] {
            let mut ok = true;
            for (ri, row) in rows.iter().enumerate() {
                let Some(row) = row.as_str() else {
                    ok = false;
                    break;
                };
                let chars: Vec<char> = row.chars().collect();
                if chars.len() != w {
                    ok = false;
                    break;
                }
                for ci in 0..w {
                    let ch = if mirror { chars[w - 1 - ci] } else { chars[ci] };
                    let cell = &cells[ri * w + ci];
                    if ch == ' ' {
                        if cell.is_some() {
                            ok = false;
                        }
                    } else {
                        let fits = match (cell, key.get(&ch.to_string())) {
                            (Some(item), Some(ing)) => ingredient_has(game, ing, item),
                            _ => false,
                        };
                        if !fits {
                            ok = false;
                        }
                    }
                }
                if !ok {
                    break;
                }
            }
            if ok {
                if let Some(res) = j.get("result").and_then(|v| game.native_recipe_result(v)) {
                    return Some(res);
                }
            }
        }
    }
    if w <= 3 && h <= 3 {
        let mut grid: Vec<Option<ItemStack>> = vec![None; 9];
        for r in 0..h {
            for c in 0..w {
                if let Some(item) = &cells[r * w + c] {
                    grid[r * 3 + c] = Some(stack_of(item, 1));
                }
            }
        }
        return game.recipes().craft(&grid, 3);
    }
    None
}

fn crafter_tick(game: &mut Game<'_>, pos: [i32; 3], nbt: &mut Compound, speed: f32) -> bool {
    if !server_side(game) {
        return false;
    }
    let due = ((game.ticks as i64) + i64::from(pos[0]) + i64::from(pos[2])).rem_euclid(5) == 0;
    if let Some((item, count)) = pair_list(nbt, "co").first().cloned() {
        if due {
            let Some((_, d)) = crafter_at(game, pos) else { return false };
            if put_on(game, add3(pos, d), &item, count) {
                pair_store(nbt, "co", &[]);
                return true;
            }
        }
        return false;
    }
    if speed.abs() < 1.0 {
        put_int(nbt, "ct", 0);
        return false;
    }
    if !due {
        return false;
    }
    let Some((front, dirv)) = crafter_at(game, pos) else { return false };
    // only the last crafter of a group works the group
    if let Some((f2, _)) = crafter_at(game, add3(pos, dirv)) {
        if f2 == front {
            put_int(nbt, "ct", 0);
            return false;
        }
    }
    let right = right_vec(front);
    let plane = [[0, 1, 0], [0, -1, 0], right, neg(right)];
    let mut members: Vec<[i32; 3]> = vec![pos];
    let mut levels: Vec<i32> = vec![0];
    let mut i = 0;
    while i < members.len() && members.len() < 81 {
        let c = members[i];
        i += 1;
        let level = levels[i - 1];
        for d in plane {
            let q = add3(c, d);
            if members.contains(&q) {
                continue;
            }
            if let Some((f2, d2)) = crafter_at(game, q) {
                if f2 == front && add3(q, d2) == c {
                    members.push(q);
                    levels.push(level + 1);
                }
            }
        }
    }
    // every crafter holds something and turns
    let mut cells_at: Vec<(i32, i32, String)> = Vec::new();
    for m in members.iter() {
        let item = if *m == pos {
            pair_list(nbt, "ci").first().map(|v| v.0.clone())
        } else {
            if read_neighbour(game, *m).map(|r| r.speed.abs() < 1.0).unwrap_or(true) {
                put_int(nbt, "ct", 0);
                return false;
            }
            game.native_with_mod_block_entity(*m, |e| pair_list(&e.nbt, "ci").first().map(|v| v.0.clone())).flatten()
        };
        let Some(item) = item else {
            put_int(nbt, "ct", 0);
            return false;
        };
        cells_at.push((m[0] * right[0] + m[2] * right[2], m[1], item));
    }
    let umin = cells_at.iter().map(|c| c.0).min().unwrap_or(0);
    let umax = cells_at.iter().map(|c| c.0).max().unwrap_or(0);
    let vmin = cells_at.iter().map(|c| c.1).min().unwrap_or(0);
    let vmax = cells_at.iter().map(|c| c.1).max().unwrap_or(0);
    let (w, h) = ((umax - umin + 1) as usize, (vmax - vmin + 1) as usize);
    if w > 9 || h > 9 {
        return false;
    }
    let mut cells: Vec<Option<String>> = vec![None; w * h];
    for c in cells_at.iter() {
        let col = (c.0 - umin) as usize;
        let row = (vmax - c.1) as usize;
        cells[row * w + col] = Some(c.2.clone());
    }
    let Some(result) = crafter_result(game, &cells, w, h) else {
        put_int(nbt, "ct", 0);
        return false;
    };
    let inc = ((speed.abs() / 4.0) as i32).clamp(1, 64);
    let progress = get_int(nbt, "ct", 0) + inc;
    // the items slide along the arrows to the last crafter while the work goes on; every crafter
    // keeps the progress, the hops to go and the time it was written, for the drawing
    let hops = levels.iter().copied().max().unwrap_or(0).max(1);
    let stamp = game.ticks as i32;
    let pct = (progress.min(60) * 100 / 60).min(100);
    let rate = inc * 100 / 60;
    for m in members.iter() {
        if *m == pos {
            put_int(nbt, "cp", pct);
            put_int(nbt, "cr", rate);
            put_int(nbt, "ch", hops);
            put_int(nbt, "cs", stamp);
        } else {
            let _ = game.native_with_mod_block_entity(*m, move |e| {
                put_int(&mut e.nbt, "cp", pct);
                put_int(&mut e.nbt, "cr", rate);
                put_int(&mut e.nbt, "ch", hops);
                put_int(&mut e.nbt, "cs", stamp);
            });
            game.native_block_entity_sync(*m);
        }
    }
    if progress < 60 {
        put_int(nbt, "ct", progress);
        return true;
    }
    put_int(nbt, "ct", 0);
    put_int(nbt, "cp", 0);
    for m in members.iter() {
        if *m == pos {
            let mut v = pair_list(nbt, "ci");
            if let Some(first) = v.first_mut() {
                first.1 -= 1;
            }
            v.retain(|e| e.1 > 0);
            pair_store(nbt, "ci", &v);
        } else {
            let _ = game.native_with_mod_block_entity(*m, |e| {
                let mut v = pair_list(&e.nbt, "ci");
                if let Some(first) = v.first_mut() {
                    first.1 -= 1;
                }
                v.retain(|e| e.1 > 0);
                pair_store(&mut e.nbt, "ci", &v);
                put_int(&mut e.nbt, "cp", 0);
            });
            game.native_block_entity_sync(*m);
        }
    }
    pair_store(nbt, "co", &[(result.item.to_string(), result.count)]);
    sfx(game, "create:crafter_craft", pos, 0.6, 1.0);
    if put_on(game, add3(pos, dirv), &result.item.to_string(), result.count) {
        pair_store(nbt, "co", &[]);
    }
    true
}


// ---- connected crafters (ConnectedInputHandler) ----
// A wrench on a crafter's edge joins it to the crafter beside it (same facing); joined crafters share their
// inputs: what goes into any one of them fills the first empty crafter of the group, one item each.

const CRAFTER_DIRS: [[i32; 3]; 6] = [[1, 0, 0], [-1, 0, 0], [0, 1, 0], [0, -1, 0], [0, 0, 1], [0, 0, -1]];

fn crafter_dir_index(d: [i32; 3]) -> usize {
    CRAFTER_DIRS.iter().position(|c| *c == d).unwrap_or(0)
}

fn crafter_bits(game: &mut Game<'_>, p: [i32; 3]) -> i32 {
    game.native_with_mod_block_entity(p, |e| get_int(&e.nbt, "cj", 0)).unwrap_or(0)
}

// The crafters joined to the one at `p` (both sides must agree).
fn crafter_links(game: &mut Game<'_>, p: [i32; 3]) -> Vec<[i32; 3]> {
    let mut out = Vec::new();
    let bits = crafter_bits(game, p);
    for (i, d) in CRAFTER_DIRS.iter().enumerate() {
        if bits & (1 << i) == 0 {
            continue;
        }
        let q = add3(p, *d);
        if game.native_block(q) != "create:mechanical_crafter" {
            continue;
        }
        if crafter_bits(game, q) & (1 << crafter_dir_index(neg(*d))) != 0 {
            out.push(q);
        }
    }
    out
}

// Every crafter of the group, in the order items fill them.
fn crafter_group(game: &mut Game<'_>, p: [i32; 3]) -> Vec<[i32; 3]> {
    let mut seen = vec![p];
    let mut at = 0;
    while at < seen.len() && seen.len() < 64 {
        let cur = seen[at];
        at += 1;
        for q in crafter_links(game, cur) {
            if !seen.contains(&q) {
                seen.push(q);
            }
        }
    }
    let front = crafter_at(game, p).map(|f| f.0).unwrap_or([0, 0, 1]);
    let right = right_vec(front);
    seen.sort_by_key(|q| (q[0] * right[0] + q[2] * right[2], q[1]));
    seen
}

// ConnectedInputHandler.shouldConnect: the edge towards `dir` of a face that is not the front, with a crafter of
// the same facing beside it (never along the facing).
fn crafter_can_join(game: &Game<'_>, p: [i32; 3], face: [i32; 3], dir: [i32; 3]) -> bool {
    let Some((front, _)) = crafter_at(game, p) else { return false };
    if axis_of(dir) == axis_of(front) || face == front {
        return false;
    }
    let q = add3(p, dir);
    matches!(crafter_at(game, q), Some((f, _)) if f == front)
}

// The face the crosshair is on and where on the block it hits (0 to 1).
fn aim_face_hit(game: &Game<'_>, p: [i32; 3]) -> Option<([i32; 3], [f64; 3])> {
    let (o, d) = game.aim()?;
    let lo = [f64::from(p[0]), f64::from(p[1]), f64::from(p[2])];
    let mut t_in = f64::MIN;
    let mut face = [0i32; 3];
    for a in 0..3 {
        if d[a].abs() < 1e-9 {
            continue;
        }
        let (t0, t1) = ((lo[a] - o[a]) / d[a], (lo[a] + 1.0 - o[a]) / d[a]);
        let (near, sign) = if t0 < t1 { (t0, -1) } else { (t1, 1) };
        if near > t_in {
            t_in = near;
            face = [0; 3];
            face[a] = sign;
        }
    }
    if t_in == f64::MIN {
        return None;
    }
    let hit = [o[0] + d[0] * t_in - lo[0], o[1] + d[1] * t_in - lo[1], o[2] + d[2] * t_in - lo[2]];
    Some((face, hit))
}


// The connected look of the crafter at `p`: the property `cn` holds the joined sides as seen on the model
// (bit 0: +x, 1: -x, 2: up, 3: down; the model faces north).
fn crafter_look_fix(game: &mut Game<'_>, p: [i32; 3]) {
    let Some((front, _)) = crafter_at(game, p) else { return };
    // where the model's +x goes in the world for this facing
    let mx = match front {
        [1, 0, 0] => [0, 0, 1],
        [0, 0, 1] => [-1, 0, 0],
        [-1, 0, 0] => [0, 0, -1],
        _ => [1, 0, 0],
    };
    let mut mask = 0;
    for q in crafter_links(game, p) {
        let d = [q[0] - p[0], q[1] - p[1], q[2] - p[2]];
        if d == mx {
            mask |= 1;
        } else if d == neg(mx) {
            mask |= 2;
        } else if d == [0, 1, 0] {
            mask |= 4;
        } else if d == [0, -1, 0] {
            mask |= 8;
        }
    }
    let now = game.native_block_property(p, "cn").map(|v| v.to_string()).unwrap_or_default();
    let want = mask.to_string();
    if now != want {
        game.native_set_block_property(p, "cn", &want);
    }
}

// A wrench near the edge of a face joins or separates the crafters. False when the click is not on such an edge.
fn crafter_edge_click(game: &mut Game<'_>, pos: [i32; 3]) -> bool {
    let Some((face, hit)) = aim_face_hit(game, pos) else { return false };
    let mut best: Option<([i32; 3], f64)> = None;
    for d in CRAFTER_DIRS.iter() {
        if axis_of(*d) == axis_of(face) {
            continue;
        }
        let a = axis_of(*d);
        let off = (hit[a] - 0.5) * f64::from(d[a]);
        if off > 0.25 && best.map(|b| off > b.1).unwrap_or(true) {
            best = Some((*d, off));
        }
    }
    let Some((dir, _)) = best else { return false };
    if !crafter_can_join(game, pos, face, dir) {
        return false;
    }
    let other = add3(pos, dir);
    let bit_a = 1 << crafter_dir_index(dir);
    let bit_b = 1 << crafter_dir_index(neg(dir));
    let was = crafter_bits(game, pos) & bit_a != 0 && crafter_bits(game, other) & bit_b != 0;
    let _ = game.native_with_mod_block_entity(pos, move |e| {
        let v = get_int(&e.nbt, "cj", 0);
        put_int(&mut e.nbt, "cj", if was { v & !bit_a } else { v | bit_a });
    });
    let _ = game.native_with_mod_block_entity(other, move |e| {
        let v = get_int(&e.nbt, "cj", 0);
        put_int(&mut e.nbt, "cj", if was { v & !bit_b } else { v | bit_b });
    });
    game.native_block_entity_sync(pos);
    game.native_block_entity_sync(other);
    crafter_look_fix(game, pos);
    crafter_look_fix(game, other);
    sfx(game, "create:wrench_rotate", pos, 0.6, 1.0);
    say(game, if was { "Mechanical Crafters: inputs separated" } else { "Mechanical Crafters: inputs connected" });
    true
}

// One item into the input of the crafter at `p`, when its slot is free (a slot holds a single item).
fn crafter_give_one(game: &mut Game<'_>, p: [i32; 3], item: &str) -> bool {
    let item = item.to_string();
    let ok = game
        .native_with_mod_block_entity(p, move |e| {
            if !pair_list(&e.nbt, "ci").is_empty() {
                return false;
            }
            pair_store(&mut e.nbt, "ci", &[(item, 1)]);
            true
        })
        .unwrap_or(false);
    if ok {
        game.native_block_entity_sync(p);
    }
    ok
}

// Items into the crafter's group: one for each free crafter, in order. How many went in.
fn crafter_group_give(game: &mut Game<'_>, p: [i32; 3], item: &str, count: u32) -> u32 {
    let mut given = 0;
    for m in crafter_group(game, p) {
        if given >= count {
            break;
        }
        if crafter_give_one(game, m, item) {
            given += 1;
        }
    }
    given
}

fn crafter_click(game: &mut Game<'_>, pos: [i32; 3], held_item: Option<String>) -> bool {
    if held_item.as_deref() == Some("create:wrench") {
        if crafter_edge_click(game, pos) {
            return true;
        }
        let now = game.native_block_property(pos, "pointing").unwrap_or_default();
        let at = POINTS.iter().position(|p| *p == now.as_str()).unwrap_or(0);
        let next = POINTS[(at + 1) % 4];
        game.native_set_block_property(pos, "pointing", next);
        sfx(game, "create:wrench_rotate", pos, 0.6, 1.0);
        say(game, &(String::from("Mechanical Crafter points ") + next));
        return true;
    }
    if held_item.is_none() {
        let out = game
            .native_with_mod_block_entity(pos, |e| {
                let v = pair_list(&e.nbt, "co");
                pair_store(&mut e.nbt, "co", &[]);
                v
            })
            .unwrap_or_default();
        if !out.is_empty() {
            game.native_block_entity_sync(pos);
            give_player(game, pos, &out);
            return true;
        }
    }
    if let Some(item) = held_item {
        let count = game.held().map(|h| h.count).unwrap_or(0);
        let took = crafter_group_give(game, pos, &item, count);
        if took > 0 {
            game.native_block_entity_sync(pos);
            sfx(game, "create:crafter_click", pos, 0.5, 1.0);
            take_held(game, took);
            return true;
        }
        return false;
    }
    let back = game
        .native_with_mod_block_entity(pos, |e| {
            let v = pair_list(&e.nbt, "ci");
            pair_store(&mut e.nbt, "ci", &[]);
            v
        })
        .unwrap_or_default();
    if back.is_empty() {
        return false;
    }
    game.native_block_entity_sync(pos);
    give_player(game, pos, &back);
    true
}

// Breaking a machine gives back what it holds.
fn spill_lists(game: &mut Game<'_>, pos: [i32; 3], keys: &[&str]) {
    let mut all: Vec<(String, u32)> = Vec::new();
    for k in keys {
        let key = String::from(*k);
        let got = game.native_with_mod_block_entity(pos, move |e| pair_list(&e.nbt, &key)).unwrap_or_default();
        all.extend(got);
    }
    let at = [f64::from(pos[0]) + 0.5, f64::from(pos[1]) + 0.5, f64::from(pos[2]) + 0.5];
    for e in all {
        game.spawn_item(stack_of(&e.0, e.1), at, [0.0, 0.1, 0.0], 10);
    }
}

// ---- the wrench: a click turns a block, sneaking with it takes the block down ----

const FACINGS: [&str; 6] = ["south", "west", "north", "east", "up", "down"];

fn sneaking(game: &Game<'_>) -> bool {
    game.keys.contains(&winit::keyboard::KeyCode::ShiftLeft)
}

// Turns a block to its next orientation: an axis goes x, y, z; a facing goes round all six ways; a valve or a
// saw (a facing with the axis_along_first flag) goes through all twelve. True when something changed.
fn wrench_rotate(game: &mut Game<'_>, pos: [i32; 3], name: &str) -> bool {
    // a piston with its arm out, or a pole that is part of that arm, cannot be turned
    if name == "create:mechanical_piston" || name == "create:sticky_mechanical_piston" {
        let ext = game.native_with_mod_block_entity(pos, |e| get_int(&e.nbt, "pext", 0)).unwrap_or(0);
        if ext > 0 {
            say(game, "Create: the piston has to be pulled back before it can be turned");
            return false;
        }
    }
    if name == PISTON_POLE {
        if let Some(f) = game.native_block_property(pos, "facing").and_then(|v| parse_dir(&v)) {
            for k in 1..=(PISTON_MAX_POLES + 1) {
                let c = pcell(pos, f, -k);
                if pole_aligned(game, c, axis_of(f)) {
                    continue;
                }
                let is_piston = matches!(kind_of(&game.native_block(c).to_string()), Some(Kind::Piston));
                let same = game.native_block_property(c, "facing").and_then(|v| parse_dir(&v)) == Some(f);
                if is_piston && same {
                    let ext = game.native_with_mod_block_entity(c, |e| get_int(&e.nbt, "pext", 0)).unwrap_or(0);
                    if ext > 0 {
                        say(game, "Create: this pole is part of an extended piston");
                        return false;
                    }
                }
                break;
            }
        }
    }
    if name == "create:belt" {
        let part = game.native_block_property(pos, "part").map(|v| v.to_string()).unwrap_or_default();
        if part == "pulley" {
            game.native_set_block_property(pos, "part", "middle");
            let at = [f64::from(pos[0]) + 0.5, f64::from(pos[1]) + 1.0, f64::from(pos[2]) + 0.5];
            game.spawn_item(stack_of("create:shaft", 1), at, [0.0, 0.1, 0.0], 10);
            return true;
        }
        return false;
    }
    if name == DEPOT_BLOCK {
        return false;
    }
    let facing = game.native_block_property(pos, "facing").map(|v| v.to_string());
    let first = game.native_block_property(pos, "axis_along_first").map(|v| v.to_string());
    if let (Some(f), Some(fi)) = (facing.as_ref(), first.as_ref()) {
        let at = FACINGS.iter().position(|x| *x == f.as_str()).unwrap_or(0) + if fi.as_str() == "true" { 6 } else { 0 };
        let n = (at + 1) % 12;
        let a = game.native_set_block_property(pos, "axis_along_first", if n >= 6 { "true" } else { "false" });
        let b = game.native_set_block_property(pos, "facing", FACINGS[n % 6]);
        return a || b;
    }
    if let Some(f) = facing {
        let start = FACINGS.iter().position(|x| *x == f.as_str()).unwrap_or(0);
        for k in 1..=6 {
            let cand = FACINGS[(start + k) % 6];
            if game.native_set_block_property(pos, "facing", cand) {
                return true;
            }
        }
        return false;
    }
    if let Some(a) = game.native_block_property(pos, "axis").map(|v| v.to_string()) {
        let next = match a.as_str() {
            "x" => "y",
            "y" => "z",
            _ => "x",
        };
        return game.native_set_block_property(pos, "axis", next);
    }
    false
}

// Takes a block down and gives it back as a drop.
fn wrench_dismantle(game: &mut Game<'_>, pos: [i32; 3]) -> bool {
    let st = game.world.block(pos[0], pos[1], pos[2]);
    let drops = game.block_loot_at(pos, st, None);
    let dim = game.dim.id().to_string();
    if !game.native_set_block(&dim, pos, BlockStateId(0), 3) {
        return false;
    }
    game.destroy_particles(pos, st);
    for d in drops {
        if &*d.item != "minecraft:air" {
            game.pop_resource(pos, d);
        }
    }
    true
}

// ---- the mechanical bearing and the windmill bearing ----
// As on Java: a bearing carries the blocks stuck together in front of it as a contraption that turns
// about the bearing axis. The mechanical bearing puts them on the move when it starts to turn (or on a
// right-click with an empty hand) and sets them down again, at the nearest right angle, when it stops.
// The windmill bearing is a source: a right-click with an empty hand assembles it, and it gives
// 1 rpm per 8 sail blocks (1 to 16 rpm) with 512 SU per rpm. Right-click a running bearing to stop it.
// What comes along is what Java takes: the block in front, everything glued to it with super glue (two
// clicks of the glue mark a box, and every block in the box is stuck to the others in it), and sails and
// wool, which stick to their own kind. A block with a block entity (a chest with its items, a furnace,
// a machine) takes its data along, kept in the bearing and put back with the block; other bearings
// never come along. The glue boxes inside a contraption travel with it and are set down turned.
// A contraption is solid as on Java: next to each player the server keeps an invisible shulker without
// AI on every carried block that is near (the game lets players stand on shulkers), moved each tick to
// where the block is. A player on a contraption that turns about a vertical axis is also carried round
// by a push (on the window of that player). On peaceful, where shulkers cannot be spawned, an invisible
// support block under the feet of the player holds them up instead (vertical axes only).
// The moving blocks live in the bearing block entity as one text (key cb) and are drawn by it.
const BEARING_MAX_BLOCKS: usize = 256;
const SAILS_PER_RPM: i32 = 8;
const WINDMILL_MAX_RPM: i32 = 16;
// Java: minimumWindmillSails 8, windmillSailsPerRPM 8, maxBlocksMoved 2048 (256 here, for the phone)
const WINDMILL_MIN_SAILS: i32 = 8;
const WINDMILL_STRESS_PER_RPM: i32 = 512;
// Set to -1 if blocks come down a quarter turn the wrong way round when a bearing stops.
const HANDED: i32 = 1;
const SIDE_PROPS: &[&str] = &["north", "east", "south", "west", "up", "down"];

#[derive(Clone, Debug, PartialEq)]
struct Moved {
    // offset from the bearing block
    at: [i32; 3],
    name: String,
    props: Vec<(String, String)>,
}

// What the client shows for one bearing: the angle it keeps adding up and the blocks it draws.
struct Shown {
    t: f64,
    angle: f64,
    text: String,
    blocks: Vec<Moved>,
    // for standing on it: its speed and turning direction, its axis, how far it reaches, and how many
    // ticks it has left of being counted as on screen
    speed: f64,
    sign: f64,
    axis: usize,
    radius: f32,
    fresh: i32,
    // the cell each drill or saw was in at the last tick of the window, by place in the list
    cells: HashMap<usize, [i32; 3]>,
}

static SHOWN: Mutex<Option<HashMap<[i32; 3], Shown>>> = Mutex::new(None);

fn windmill_rpm(nbt: &Compound) -> f32 {
    if get_int(nbt, "run", 0) != 1 {
        return 0.0;
    }
    (get_int(nbt, "sails", 0) / SAILS_PER_RPM).clamp(1, WINDMILL_MAX_RPM) as f32
}

fn put_text(n: &mut Compound, k: &str, v: &str) {
    n.insert(JavaString::from(k), Tag::String(JavaString::from(v)));
}

fn is_sail(name: &str) -> bool {
    (name.starts_with("create:") && (name.ends_with("_sail") || name == "create:sail_frame")) || name.ends_with("_wool")
}

// Blocks that keep data of their own (kept for tests of what a builder usually carries).
#[allow(dead_code)]
fn has_entity(name: &str) -> bool {
    if kind_of(name).is_some() || name == DEPOT_BLOCK {
        return true;
    }
    const WORDS: &[&str] = &[
        "chest", "barrel", "furnace", "smoker", "hopper", "dropper", "dispenser", "sign", "banner", "bed", "shulker",
        "spawner", "beacon", "brewing", "enchanting", "lectern", "jukebox", "campfire", "skull", "head", "bell",
        "command", "structure", "conduit", "sculk", "pot", "crafter", "bearing", "drill", "press", "motor", "crank",
        "belt",
    ];
    WORDS.iter().any(|w| name.contains(*w))
}

// Building materials (kept for tests of what a builder usually carries).
#[allow(dead_code)]
fn structure_block(name: &str) -> bool {
    if has_entity(name) {
        return false;
    }
    if name.starts_with("create:") {
        return !name.ends_with("_part");
    }
    let Some(rest) = name.strip_prefix("minecraft:") else { return false };
    if rest.contains("_ore") {
        return false;
    }
    const WORDS: &[&str] = &[
        "planks", "wool", "concrete", "terracotta", "stripped_", "_slab", "_stairs", "_fence", "_wall", "bricks", "glass",
        "copper", "iron_block", "gold_block", "carpet", "scaffolding", "bamboo_block", "_trapdoor", "iron_bars", "ladder",
    ];
    WORDS.iter().any(|w| rest.contains(*w))
}

fn movable_name(game: &mut Game<'_>, p: [i32; 3]) -> Option<String> {
    let state = game.world.block(p[0], p[1], p[2]);
    let facts = game.res.facts().get(state).clone();
    if facts.hardness < 0.0 {
        return None;
    }
    let name = facts.name.to_string();
    if carriable(&name) {
        Some(name)
    } else {
        None
    }
}

// Anything but air, liquids and the bearings themselves can be glued and carried; a block that keeps
// data of its own (a chest, a furnace, a machine) takes its data along.
fn carriable(name: &str) -> bool {
    if is_air(name) || matches!(kind_of(name), Some(Kind::Bearing | Kind::Windmill | Kind::Support)) {
        return false;
    }
    !matches!(name, "minecraft:water" | "minecraft:lava" | "minecraft:bubble_column")
}

// A quarter turn about the positive direction of `axis` (right-handed).
fn quarter(v: [i32; 3], axis: usize) -> [i32; 3] {
    match axis {
        0 => [v[0], -v[2], v[1]],
        1 => [v[2], v[1], -v[0]],
        _ => [-v[1], v[0], v[2]],
    }
}

fn turn(v: [i32; 3], axis: usize, turns: i32) -> [i32; 3] {
    let mut r = v;
    for _ in 0..turns.rem_euclid(4) {
        r = quarter(r, axis);
    }
    r
}

// The block properties after the same turn: facings and axes follow, the sides of fences and walls move round.
fn turned_props(props: &[(String, String)], axis: usize, turns: i32) -> Vec<(String, String)> {
    let t = turns.rem_euclid(4);
    let mut out = Vec::new();
    for (k, v) in props {
        let mut key = k.clone();
        let mut val = v.clone();
        if k.as_str() == "facing" {
            if let Some(d) = parse_dir(v) {
                val = dir_name(turn(d, axis, t)).to_string();
            }
        } else if k.as_str() == "axis" {
            if let Some(a) = parse_axis(v) {
                if t % 2 == 1 && a != axis {
                    val = axis_char(3 - a - axis).to_string();
                }
            }
        } else if k.as_str() == "rotation" && axis == 1 {
            if let Ok(n) = v.parse::<i32>() {
                // 16 steps for a full turn, a quarter turn is 4 of them (clockwise seen from above)
                val = (n - 4 * t * HANDED).rem_euclid(16).to_string();
            }
        } else if SIDE_PROPS.iter().any(|s| *s == k.as_str()) {
            if let Some(d) = parse_dir(k) {
                key = dir_name(turn(d, axis, t)).to_string();
            }
        }
        out.push((key, val));
    }
    out
}

// The carried blocks as text: dx,dy,dz|name|key=value,key=value;...
fn moved_encode(list: &[Moved]) -> String {
    let mut text = String::new();
    for (i, m) in list.iter().enumerate() {
        if i > 0 {
            text.push(';');
        }
        text.push_str(&m.at[0].to_string());
        text.push(',');
        text.push_str(&m.at[1].to_string());
        text.push(',');
        text.push_str(&m.at[2].to_string());
        text.push('|');
        text.push_str(&m.name);
        text.push('|');
        for (j, (k, v)) in m.props.iter().enumerate() {
            if j > 0 {
                text.push(',');
            }
            text.push_str(k);
            text.push('=');
            text.push_str(v);
        }
    }
    text
}

fn moved_decode(text: &str) -> Vec<Moved> {
    let mut out = Vec::new();
    for part in text.split(';') {
        let mut f = part.splitn(3, '|');
        let (Some(at), Some(name), Some(props)) = (f.next(), f.next(), f.next()) else { continue };
        let nums: Vec<i32> = at.split(',').filter_map(|s| s.parse::<i32>().ok()).collect();
        if nums.len() != 3 || name.is_empty() {
            continue;
        }
        let mut list = Vec::new();
        for kv in props.split(',') {
            if let Some((k, v)) = kv.split_once('=') {
                list.push((k.to_string(), v.to_string()));
            }
        }
        out.push(Moved { at: [nums[0], nums[1], nums[2]], name: name.to_string(), props: list });
    }
    out
}


// ---- super glue ----
// A glue box is two corners (min and max block of the box). All blocks in one box are stuck to each
// other. Boxes live in a file of the world folder (create_super_glue.txt), loaded when the world changes.
const GLUE_MAX_SIDE: i32 = 24;
const GLUE_FILE: &str = "create_super_glue.txt";
const GLUE_ITEM: &str = "create:super_glue";

#[derive(Clone, Copy, Debug, PartialEq)]
struct GlueBox {
    min: [i32; 3],
    max: [i32; 3],
}

impl GlueBox {
    fn new(a: [i32; 3], b: [i32; 3]) -> GlueBox {
        GlueBox {
            min: [a[0].min(b[0]), a[1].min(b[1]), a[2].min(b[2])],
            max: [a[0].max(b[0]), a[1].max(b[1]), a[2].max(b[2])],
        }
    }
    fn has(&self, p: [i32; 3]) -> bool {
        (0..3).all(|i| p[i] >= self.min[i] && p[i] <= self.max[i])
    }
    // The box after a quarter turn about `axis` through the origin, `turns` times.
    fn turned(&self, axis: usize, turns: i32) -> GlueBox {
        GlueBox::new(turn(self.min, axis, turns), turn(self.max, axis, turns))
    }
    fn moved(&self, by: [i32; 3]) -> GlueBox {
        GlueBox {
            min: [self.min[0] + by[0], self.min[1] + by[1], self.min[2] + by[2]],
            max: [self.max[0] + by[0], self.max[1] + by[1], self.max[2] + by[2]],
        }
    }
}

struct GlueStore {
    world: String,
    boxes: Vec<(String, GlueBox)>,
    // the first corner a player marked, with its dimension
    pending: Option<(String, [i32; 3])>,
}

static GLUE: Mutex<Option<GlueStore>> = Mutex::new(None);

fn glue_encode(boxes: &[(String, GlueBox)]) -> String {
    let mut text = String::new();
    for (dim, b) in boxes {
        text.push_str(dim);
        for v in b.min.iter().chain(b.max.iter()) {
            text.push(' ');
            text.push_str(&v.to_string());
        }
        text.push('\n');
    }
    text
}

fn glue_decode(text: &str) -> Vec<(String, GlueBox)> {
    let mut out = Vec::new();
    for line in text.lines() {
        let mut f = line.split(' ');
        let Some(dim) = f.next() else { continue };
        let nums: Vec<i32> = f.filter_map(|s| s.parse::<i32>().ok()).collect();
        if dim.is_empty() || nums.len() != 6 {
            continue;
        }
        out.push((dim.to_string(), GlueBox { min: [nums[0], nums[1], nums[2]], max: [nums[3], nums[4], nums[5]] }));
    }
    out
}

fn glue_path(game: &Game<'_>) -> Option<std::path::PathBuf> {
    game.native_world_dir().map(|d| d.join(GLUE_FILE))
}

// Runs `f` on the glue of the open world, loading it first when the world is another one.
// A box that was just glued: the window game shows its connections for a moment (glue_fx).
static GLUE_FLASH: Mutex<Vec<(GlueBox, i32)>> = Mutex::new(Vec::new());

fn glue_flash(b: GlueBox) {
    if let Ok(mut g) = GLUE_FLASH.lock() {
        if g.len() < 8 {
            g.push((b, 24));
        }
    }
}

fn glue_dust(game: &mut Game<'_>, rgb: [f32; 3], scale: f32, at: [f64; 3]) {
    use horizon_client::particles::ParticleOptions;
    game.particles.add_with(&ParticleOptions::dust(rgb, scale), at, [0.0, 0.0, 0.0], true, true);
}

// A line of dust points close together (so it reads as one thin line, as the outlines of Create do). `phase`
// thins the points so that each one is shown again every 4 ticks, which keeps the line steady without flooding.
fn glue_line(game: &mut Game<'_>, from: [f64; 3], to: [f64; 3], rgb: [f32; 3], scale: f32, phase: i32, budget: &mut i32) {
    let len = ((to[0] - from[0]).powi(2) + (to[1] - from[1]).powi(2) + (to[2] - from[2]).powi(2)).sqrt();
    // a point every sixteenth of a block, so the dust reads as one solid line like Create's outline
    let gap = 0.125;
    let n = (len / gap).ceil().max(1.0) as i32;
    let _ = phase;
    for i in 0..=n {
        if *budget <= 0 {
            return;
        }
        let t = f64::from(i) / f64::from(n);
        let at = [from[0] + (to[0] - from[0]) * t, from[1] + (to[1] - from[1]) * t, from[2] + (to[2] - from[2]) * t];
        glue_dust(game, rgb, scale, at);
        *budget -= 1;
    }
}

// The 12 edges of a box (min and max block, both inside it) as lines, a hair outside the blocks.
fn glue_outline(game: &mut Game<'_>, b: &GlueBox, rgb: [f32; 3], scale: f32, phase: i32, budget: &mut i32) {
    let e = 0.01;
    let lo = [f64::from(b.min[0]) - e, f64::from(b.min[1]) - e, f64::from(b.min[2]) - e];
    let hi = [f64::from(b.max[0] + 1) + e, f64::from(b.max[1] + 1) + e, f64::from(b.max[2] + 1) + e];
    for a in 0..3 {
        let (u, v) = ((a + 1) % 3, (a + 2) % 3);
        for cu in [lo[u], hi[u]] {
            for cv in [lo[v], hi[v]] {
                let mut from = [0.0f64; 3];
                from[a] = lo[a];
                from[u] = cu;
                from[v] = cv;
                let mut to = from;
                to[a] = hi[a];
                glue_line(game, from, to, rgb, scale, phase, budget);
            }
        }
    }
}

// Create's outline colours: the glue boxes 0x4D9162, the one being made 0x68C586, links 0xB5F2C6, and 0xC5B548 for
// links that carry a shaft, cogwheel or other kinetic block.
const GLUE_PASSIVE: [f32; 3] = [0.302, 0.569, 0.384];
const GLUE_HIGHLIGHT: [f32; 3] = [0.408, 0.773, 0.525];
const GLUE_LINK: [f32; 3] = [0.710, 0.949, 0.776];
const GLUE_KINETIC: [f32; 3] = [0.773, 0.710, 0.282];

// The links inside a box: a line from the middle of each block to the middle of its touching neighbour, as the
// glued faces join the blocks. A link with a shaft, cogwheel or any kinetic block on it has the second colour.
fn glue_links(game: &mut Game<'_>, b: &GlueBox, phase: i32, budget: &mut i32) {
    let mut made = 0;
    for x in b.min[0]..=b.max[0] {
        for y in b.min[1]..=b.max[1] {
            for z in b.min[2]..=b.max[2] {
                let here = [x, y, z];
                let name = game.native_block(here);
                if is_air(&name) {
                    continue;
                }
                let mine = kind_of(&name).is_some();
                for a in 0..3 {
                    let mut n = here;
                    n[a] += 1;
                    if n[a] > b.max[a] {
                        continue;
                    }
                    let other = game.native_block(n);
                    if is_air(&other) {
                        continue;
                    }
                    let kin = mine || kind_of(&other).is_some();
                    let c = [f64::from(x) + 0.5, f64::from(y) + 0.5, f64::from(z) + 0.5];
                    let mut d = c;
                    d[a] += 1.0;
                    let rgb = if kin { GLUE_KINETIC } else { GLUE_LINK };
                    glue_line(game, c, d, rgb, 0.45, phase, budget);
                    made += 1;
                    if made >= 24 || *budget <= 0 {
                        return;
                    }
                }
            }
        }
    }
}

// What the player sees of the super glue, in the window game: while the glue is held, the outline of every glue box
// near the player, the first corner that was marked (brighter), and for a moment after a box is made the links
// between its blocks (the middle of each face where two blocks of the box touch, shafts and cogwheels included).
fn glue_fx(game: &mut Game<'_>) {
    let Some(pl) = game.native_player() else { return };
    let p = [pl.x, pl.y, pl.z];
    let tick = game.ticks as i32;
    let holding = game.held().map(|h| &*h.item == GLUE_ITEM).unwrap_or(false);
    // the dust lasts a good while, so the picture is renewed every third tick (every tick was what made it lag)
    let draw_now = tick.rem_euclid(3) == 0;
    if holding && draw_now {
        let mut budget = 320;
        let near = |b: &GlueBox| {
            let c = [
                f64::from(b.min[0] + b.max[0]) * 0.5 + 0.5,
                f64::from(b.min[1] + b.max[1]) * 0.5 + 0.5,
                f64::from(b.min[2] + b.max[2]) * 0.5 + 0.5,
            ];
            let d = (c[0] - p[0]).powi(2) + (c[1] - p[1]).powi(2) + (c[2] - p[2]).powi(2);
            d < 20.0 * 20.0
        };
        let dist = |b: &GlueBox| {
            let c = [
                f64::from(b.min[0] + b.max[0]) * 0.5 + 0.5 - p[0],
                f64::from(b.min[1] + b.max[1]) * 0.5 + 0.5 - p[1],
                f64::from(b.min[2] + b.max[2]) * 0.5 + 0.5 - p[2],
            ];
            c[0] * c[0] + c[1] * c[1] + c[2] * c[2]
        };
        let mut boxes: Vec<GlueBox> = glue_boxes_here(game).into_iter().filter(|b| near(b)).collect();
        boxes.sort_by(|a, b| dist(a).partial_cmp(&dist(b)).unwrap_or(std::cmp::Ordering::Equal));
        boxes.truncate(4);
        for b in boxes.iter() {
            glue_outline(game, b, GLUE_PASSIVE, 0.3, tick, &mut budget);
        }
        let dim = game.dim.id().to_string();
        let pending = with_glue(game, |g| g.pending.clone()).flatten();
        if let Some((d, a)) = pending {
            if d == dim {
                let mut own = 100;
                glue_outline(game, &GlueBox::new(a, a), GLUE_HIGHLIGHT, 0.55, tick, &mut own);
            }
        }
    }
    let flashes: Vec<(GlueBox, i32)> = match GLUE_FLASH.lock() {
        Ok(mut g) => {
            for f in g.iter_mut() {
                f.1 -= 1;
            }
            let out = g.clone();
            g.retain(|f| f.1 > 0);
            out
        }
        Err(_) => Vec::new(),
    };
    if !draw_now {
        return;
    }
    for (b, _left) in flashes {
        let mut budget = 240;
        glue_outline(game, &b, GLUE_HIGHLIGHT, 0.55, tick, &mut budget);
        let mut links = 120;
        glue_links(game, &b, tick, &mut links);
    }
}

// The belt connector in hand, as Create shows it: the shaft that was clicked first is outlined, and while the
// crosshair is on another shaft the whole belt that would be made is outlined, green when it can be made and
// red when it cannot (not on one axis, too far, or something in the way). Same line style as the glue.
const BELT_FAIL: [f32; 3] = [0.620, 0.169, 0.169];

fn belt_preview_fx(game: &mut Game<'_>) {
    let holding = game.held().map(|h| &*h.item == "create:belt_connector").unwrap_or(false);
    if !holding {
        return;
    }
    let tick = game.ticks as i32;
    if tick.rem_euclid(3) != 0 {
        return;
    }
    let first = PENDING.lock().ok().and_then(|p| *p);
    let Some((o, d)) = game.aim() else { return };
    let mut aimed: Option<[i32; 3]> = None;
    let mut t = 0.0f64;
    while t < 6.0 {
        let q = [(o[0] + d[0] * t).floor() as i32, (o[1] + d[1] * t).floor() as i32, (o[2] + d[2] * t).floor() as i32];
        if !is_air(&game.native_block(q)) {
            aimed = Some(q);
            break;
        }
        t += 0.05;
    }
    let mut budget = 160;
    if let Some(a) = first {
        glue_outline(game, &GlueBox::new(a, a), GLUE_HIGHLIGHT, 0.55, tick, &mut budget);
    }
    let Some(pos) = aimed else { return };
    let Some((axis, _)) = connector_axis(game, pos) else { return };
    let Some(a) = first else {
        glue_outline(game, &GlueBox::new(pos, pos), GLUE_PASSIVE, 0.45, tick, &mut budget);
        return;
    };
    if a == pos {
        return;
    }
    let h = if axis == 0 { 2 } else { 0 };
    let delta = [pos[0] - a[0], pos[1] - a[1], pos[2] - a[2]];
    let len = delta[h].abs();
    let mut ok = match connector_axis(game, a) {
        Some((axis_a, _)) => {
            axis_a == axis
                && delta[axis] == 0
                && ((delta[1] == 0 && len >= 1 && len <= 19) || (delta[1] != 0 && delta[1].abs() <= 19 && (len == 0 || len == delta[1].abs())))
        }
        None => false,
    };
    if ok {
        let mut dir = [0; 3];
        dir[h] = delta[h].signum();
        dir[1] = delta[1].signum();
        let steps = if delta[1] != 0 { delta[1].abs() } else { len };
        for i in 1..steps {
            let q = [a[0] + dir[0] * i, a[1] + dir[1] * i, a[2] + dir[2] * i];
            if !is_air(&game.native_block(q)) {
                ok = false;
                break;
            }
        }
    }
    let rgb = if ok { GLUE_HIGHLIGHT } else { BELT_FAIL };
    glue_outline(game, &GlueBox::new(a, pos), rgb, 0.55, tick, &mut budget);
    // the line along the belt, from shaft to shaft
    let c = [f64::from(a[0]) + 0.5, f64::from(a[1]) + 0.5, f64::from(a[2]) + 0.5];
    let e = [f64::from(pos[0]) + 0.5, f64::from(pos[1]) + 0.5, f64::from(pos[2]) + 0.5];
    glue_line(game, c, e, if ok { GLUE_LINK } else { BELT_FAIL }, 0.45, tick, &mut budget);
}

fn with_glue<R>(game: &Game<'_>, f: impl FnOnce(&mut GlueStore) -> R) -> Option<R> {
    let world = game.native_world_dir().map(|d| d.to_string_lossy().to_string()).unwrap_or_default();
    let mut guard = GLUE.lock().ok()?;
    // the window game may not know the world folder: it then reads the boxes the server side loaded
    let reload = match guard.as_ref() {
        Some(g) => !world.is_empty() && g.world != world,
        None => true,
    };
    if reload {
        let boxes = match glue_path(game) {
            Some(path) => glue_decode(&std::fs::read_to_string(path).unwrap_or_default()),
            None => Vec::new(),
        };
        *guard = Some(GlueStore { world, boxes, pending: None });
    }
    let store = guard.as_mut()?;
    Some(f(store))
}

fn glue_save(game: &Game<'_>) {
    let Some(path) = glue_path(game) else { return };
    let text = with_glue(game, |g| glue_encode(&g.boxes)).unwrap_or_default();
    let _ = std::fs::write(path, text);
}

// A click of the glue on a block: the first marks a corner, the second makes the box.
fn glue_click(game: &mut Game<'_>, pos: [i32; 3]) {
    let dim = game.dim.id().to_string();
    let first = with_glue(game, |g| g.pending.take());
    let Some(first) = first else { return };
    match first {
        Some((d, a)) if d == dim => {
            let b = GlueBox::new(a, pos);
            let side = |i: usize| b.max[i] - b.min[i] + 1;
            if side(0) > GLUE_MAX_SIDE || side(1) > GLUE_MAX_SIDE || side(2) > GLUE_MAX_SIDE {
                say(game, &("Super Glue: a box is at most ".to_string() + &GLUE_MAX_SIDE.to_string() + " blocks long, start again"));
                return;
            }
            let _ = with_glue(game, |g| g.boxes.push((dim.clone(), b)));
            glue_save(game);
            sfx(game, "create:slime_added", pos, 0.6, 1.0);
            glue_flash(b);
            say(
                game,
                &("Super Glue: stuck ".to_string()
                    + &side(0).to_string()
                    + " x "
                    + &side(1).to_string()
                    + " x "
                    + &side(2).to_string()
                    + " blocks together"),
            );
        }
        _ => {
            let _ = with_glue(game, |g| g.pending = Some((dim.clone(), pos)));
            sfx(game, "create:slime_added", pos, 0.4, 1.3);
            say(
                game,
                &("Super Glue: first corner ".to_string()
                    + &pos[0].to_string()
                    + " "
                    + &pos[1].to_string()
                    + " "
                    + &pos[2].to_string()
                    + ", click the other corner"),
            );
        }
    }
}

// The glue boxes of this dimension.
fn glue_boxes_here(game: &Game<'_>) -> Vec<GlueBox> {
    let dim = game.dim.id().to_string();
    with_glue(game, |g| g.boxes.iter().filter(|(d, _)| *d == dim).map(|(_, b)| *b).collect()).unwrap_or_default()
}

// Glue boxes whose blocks have been broken go with them: a box that holds fewer than two blocks glues nothing.
// Vanilla blocks give no break event, so the boxes near the player are looked at every half second; one must
// stay empty for three looks in a row (a block being moved is gone for a moment).
static GLUE_EMPTY: Mutex<Option<HashMap<[i32; 6], u8>>> = Mutex::new(None);

fn glue_prune(game: &mut Game<'_>, player: [f64; 3]) {
    if (game.ticks as i64).rem_euclid(10) != 0 {
        return;
    }
    let boxes = glue_boxes_here(game);
    if boxes.is_empty() {
        return;
    }
    let mut seen_empty: Vec<[i32; 6]> = Vec::new();
    for b in &boxes {
        let mid = [
            f64::from(b.min[0] + b.max[0]) / 2.0,
            f64::from(b.min[1] + b.max[1]) / 2.0,
            f64::from(b.min[2] + b.max[2]) / 2.0,
        ];
        let d2 = (mid[0] - player[0]).powi(2) + (mid[1] - player[1]).powi(2) + (mid[2] - player[2]).powi(2);
        if d2 > 20.0 * 20.0 {
            continue;
        }
        let mut solid = 0;
        'scan: for x in b.min[0]..=b.max[0] {
            for y in b.min[1]..=b.max[1] {
                for z in b.min[2]..=b.max[2] {
                    if game.world.block(x, y, z).0 != 0 {
                        solid += 1;
                        if solid >= 2 {
                            break 'scan;
                        }
                    }
                }
            }
        }
        if solid < 2 {
            seen_empty.push([b.min[0], b.min[1], b.min[2], b.max[0], b.max[1], b.max[2]]);
        }
    }
    let mut dead: Vec<GlueBox> = Vec::new();
    if let Ok(mut g) = GLUE_EMPTY.lock() {
        let map = g.get_or_insert_with(HashMap::new);
        map.retain(|k, _| seen_empty.contains(k));
        for k in &seen_empty {
            let n = map.entry(*k).or_insert(0);
            *n += 1;
            if *n >= 3 {
                dead.push(GlueBox { min: [k[0], k[1], k[2]], max: [k[3], k[4], k[5]] });
            }
        }
        map.retain(|_, n| *n < 3);
    }
    if dead.is_empty() {
        return;
    }
    let dim = game.dim.id().to_string();
    let _ = with_glue(game, |g| g.boxes.retain(|(d, b)| !(*d == dim && dead.contains(b))));
    glue_save(game);
}

// A piston moves the glue boxes whose blocks it carries along with them (called before the blocks move).
fn glue_shift(game: &mut Game<'_>, cells: &HashSet<[i32; 3]>, step: [i32; 3]) {
    let dim = game.dim.id().to_string();
    let here = glue_boxes_here(game);
    let mut moved: Vec<(GlueBox, GlueBox)> = Vec::new();
    for b in here {
        let mut inside = 0;
        let mut solid = 0;
        for x in b.min[0]..=b.max[0] {
            for y in b.min[1]..=b.max[1] {
                for z in b.min[2]..=b.max[2] {
                    let c = [x, y, z];
                    if cells.contains(&c) {
                        inside += 1;
                        solid += 1;
                    } else if game.world.block(c[0], c[1], c[2]).0 != 0 {
                        solid += 1;
                    }
                }
            }
        }
        if inside > 0 && inside == solid {
            moved.push((b, b.moved(step)));
        }
    }
    if moved.is_empty() {
        return;
    }
    let _ = with_glue(game, |g| {
        for (d, b) in g.boxes.iter_mut() {
            if *d == dim {
                if let Some((_, n)) = moved.iter().find(|(o, _)| *o == *b) {
                    *b = *n;
                }
            }
        }
    });
    glue_save(game);
}

// Takes the glue boxes whose every block is carried (air cells do not count) out of the world, as
// offsets from the bearing, so they travel with the contraption.
fn glue_take(game: &mut Game<'_>, pos: [i32; 3], carried: &HashSet<[i32; 3]>) -> Vec<GlueBox> {
    let dim = game.dim.id().to_string();
    let here = glue_boxes_here(game);
    let mut taken: Vec<GlueBox> = Vec::new();
    for b in here {
        let mut inside = 0;
        let mut solid = 0;
        for x in b.min[0]..=b.max[0] {
            for y in b.min[1]..=b.max[1] {
                for z in b.min[2]..=b.max[2] {
                    let c = [x, y, z];
                    if carried.contains(&c) {
                        inside += 1;
                        solid += 1;
                    } else if game.world.block(c[0], c[1], c[2]).0 != 0 {
                        solid += 1;
                    }
                }
            }
        }
        if inside > 0 && inside == solid {
            taken.push(b);
        }
    }
    if taken.is_empty() {
        return Vec::new();
    }
    let _ = with_glue(game, |g| g.boxes.retain(|(d, b)| !(*d == dim && taken.contains(b))));
    glue_save(game);
    taken.iter().map(|b| b.moved([-pos[0], -pos[1], -pos[2]])).collect()
}

fn glue_boxes_encode(list: &[GlueBox]) -> String {
    let mut text = String::new();
    for (i, b) in list.iter().enumerate() {
        if i > 0 {
            text.push(';');
        }
        let nums = [b.min[0], b.min[1], b.min[2], b.max[0], b.max[1], b.max[2]];
        for (j, n) in nums.iter().enumerate() {
            if j > 0 {
                text.push(',');
            }
            text.push_str(&n.to_string());
        }
    }
    text
}

fn glue_boxes_decode(text: &str) -> Vec<GlueBox> {
    let mut out = Vec::new();
    for part in text.split(';') {
        let nums: Vec<i32> = part.split(',').filter_map(|s| s.parse::<i32>().ok()).collect();
        if nums.len() == 6 {
            out.push(GlueBox { min: [nums[0], nums[1], nums[2]], max: [nums[3], nums[4], nums[5]] });
        }
    }
    out
}

// Puts the carried boxes back into the world, turned like the blocks.
fn glue_give_back(game: &mut Game<'_>, pos: [i32; 3], axis: usize, gl: &str, ang: f32) {
    let list = glue_boxes_decode(gl);
    if list.is_empty() {
        return;
    }
    let turns = (((ang / 90.0).round() as i32) * HANDED).rem_euclid(4);
    let dim = game.dim.id().to_string();
    let _ = with_glue(game, |g| {
        for b in &list {
            g.boxes.push((dim.clone(), b.turned(axis, turns).moved(pos)));
        }
    });
    glue_save(game);
}

// Whether a box glues these two touching blocks together.
fn glued(boxes: &[GlueBox], a: [i32; 3], b: [i32; 3]) -> bool {
    boxes.iter().any(|x| x.has(a) && x.has(b))
}

// Finds the blocks to carry: the front block, what is glued to it, and sails and wool touching their kind.
fn bearing_collect(game: &mut Game<'_>, pos: [i32; 3], me: &Node) -> Result<(Vec<Moved>, i32), String> {
    let anchor = [pos[0] + me.front[0], pos[1] + me.front[1], pos[2] + me.front[2]];
    let boxes = glue_boxes_here(game);
    let mut found: Vec<Moved> = Vec::new();
    let mut seen: HashSet<[i32; 3]> = HashSet::new();
    let mut queue: Vec<[i32; 3]> = vec![anchor];
    seen.insert(anchor);
    let mut sails = 0;
    let mut i = 0;
    while i < queue.len() {
        let p = queue[i];
        i += 1;
        let Some(name) = movable_name(game, p) else { continue };
        if found.len() >= BEARING_MAX_BLOCKS {
            return Err("more than ".to_string() + &BEARING_MAX_BLOCKS.to_string() + " blocks are stuck together");
        }
        // the whole block state, as the addon keeps it: every property the block has
        let mut props: Vec<(String, String)> = Vec::new();
        let state = game.world.block(p[0], p[1], p[2]);
        if let Some(st) = game.pack.assets.registry.state(state) {
            for (k, v) in st.properties.iter() {
                props.push((k.to_string(), v.to_string()));
            }
        }
        let sail = is_sail(&name);
        if sail {
            sails += 1;
        }
        found.push(Moved { at: [p[0] - pos[0], p[1] - pos[1], p[2] - pos[2]], name, props });
        for a in 0..3 {
            for d in [-1, 1] {
                let mut q = p;
                q[a] += d;
                if seen.contains(&q) {
                    continue;
                }
                let sticks = glued(&boxes, p, q) || (sail && is_sail(&game.native_block(q)));
                if sticks {
                    seen.insert(q);
                    queue.push(q);
                }
            }
        }
    }
    if me.kind == Kind::Windmill && sails < WINDMILL_MIN_SAILS {
        return Err(
            "the attached structure does not include enough sail-like blocks: ".to_string()
                + &sails.to_string()
                + ", a minimum of "
                + &WINDMILL_MIN_SAILS.to_string()
                + " are required",
        );
    }
    Ok((found, sails))
}

fn carried_set(pos: [i32; 3], list: &[Moved]) -> HashSet<[i32; 3]> {
    list.iter().map(|m| [pos[0] + m.at[0], pos[1] + m.at[1], pos[2] + m.at[2]]).collect()
}

fn get_bes(n: &Compound) -> Compound {
    match n.get(&JavaString::from("bes")) {
        Some(Tag::Compound(c)) => c.clone(),
        _ => Compound::new(),
    }
}

// The data of the carried blocks that have a block entity, saved as the game saves them, by place in the list.
fn bearing_entities(game: &Game<'_>, pos: [i32; 3], list: &[Moved]) -> Compound {
    let mut out = Compound::new();
    for (i, m) in list.iter().enumerate() {
        let key = (pos[0] + m.at[0], pos[1] + m.at[1], pos[2] + m.at[2]);
        if let Some(be) = game.world.block_entities.get(&key) {
            let tag = horizon_client::save::encode_block_entity(key, be, &m.name);
            out.insert(JavaString::from(i.to_string().as_str()), tag);
        }
    }
    out
}

fn bearing_remove(game: &mut Game<'_>, pos: [i32; 3], list: &[Moved]) {
    let dim = game.dim.id().to_string();
    for m in list {
        let p = [pos[0] + m.at[0], pos[1] + m.at[1], pos[2] + m.at[2]];
        // its data is kept in the bearing; taken out first so nothing spills
        game.world.block_entities.remove(&(p[0], p[1], p[2]));
        game.native_set_block(&dim, p, BlockStateId(0), 3);
    }
}

fn bearing_fill(nbt: &mut Compound, list: &[Moved], sails: i32, gl: &str, bes: Compound) {
    put_text(nbt, "cb", &moved_encode(list));
    nbt.insert(JavaString::from("bes"), Tag::Compound(bes));
    put_text(nbt, "gl", gl);
    put_text(nbt, "bsup", "");
    put_int(nbt, "run", 1);
    put_int(nbt, "sails", sails);
    put_f32(nbt, "ang", 0.0);
}

fn bearing_clear(nbt: &mut Compound) {
    put_text(nbt, "psx", "");
    nbt.insert(JavaString::from("bes"), Tag::Compound(Compound::new()));
    put_text(nbt, "cb", "");
    put_text(nbt, "gl", "");
    put_text(nbt, "bsup", "");
    put_int(nbt, "run", 0);
    put_int(nbt, "sails", 0);
    put_int(nbt, "stl", 0);
    put_int(nbt, "psb", 0);
    put_text(nbt, "crk", "");
    put_f32(nbt, "ang", 0.0);
}

// Sets the carried blocks down at the nearest right angle. A spot that is taken gets the item instead.
fn bearing_place_back(game: &mut Game<'_>, pos: [i32; 3], axis: usize, cb: &str, ang: f32, bes: &Compound) -> usize {
    let list = moved_decode(cb);
    let turns = (((ang / 90.0).round() as i32) * HANDED).rem_euclid(4);
    let dim = game.dim.id().to_string();
    for (i, m) in list.iter().enumerate() {
        let off = turn(m.at, axis, turns);
        let p = [pos[0] + off[0], pos[1] + off[1], pos[2] + off[2]];
        let free = is_air(&game.native_block(p));
        let base = game.pack.assets.registry.default_state(&m.name);
        match base {
            Some(b) if free => {
                game.native_set_block(&dim, p, b, 3);
                for (k, v) in turned_props(&m.props, axis, turns) {
                    game.native_set_block_property(p, &k, &v);
                }
                // the data it had, put back at its new place
                if let Some(Tag::Compound(saved)) = bes.get(&JavaString::from(i.to_string().as_str())) {
                    let mut c = saved.clone();
                    c.insert(JavaString::from("x"), Tag::Int(p[0]));
                    c.insert(JavaString::from("y"), Tag::Int(p[1]));
                    c.insert(JavaString::from("z"), Tag::Int(p[2]));
                    if let Some((_, be)) = horizon_client::save::decode_block_entity(&Tag::Compound(c)) {
                        game.world.block_entities.insert((p[0], p[1], p[2]), be);
                    }
                }
            }
            _ => {
                let at = [f64::from(p[0]) + 0.5, f64::from(p[1]) + 0.5, f64::from(p[2]) + 0.5];
                game.spawn_item(stack_of(&m.name, 1), at, [0.0, 0.1, 0.0], 10);
            }
        }
    }
    list.len()
}

fn bearing_said(game: &mut Game<'_>, me: &Node, text: &str) {
    say(game, &(me.kind.label().to_string() + ": " + text));
}

fn bearing_assembled(game: &mut Game<'_>, me: &Node, count: usize, sails: i32) {
    let mut text = "assembled ".to_string() + &count.to_string() + " blocks";
    if me.kind == Kind::Windmill {
        let rpm = (sails / SAILS_PER_RPM).clamp(1, WINDMILL_MAX_RPM);
        text = text + ", " + &sails.to_string() + " sails, " + &rpm.to_string() + " rpm";
    }
    bearing_said(game, me, &text);
}

// Stops a running bearing from outside its own tick (a right-click, or the bearing being broken).
fn bearing_release(game: &mut Game<'_>, pos: [i32; 3]) -> bool {
    let Some(me) = node_at(game, pos) else { return false };
    let state = game.native_with_mod_block_entity(pos, |e| {
        (
            get_int(&e.nbt, "run", 0),
            get_text(&e.nbt, "cb"),
            get_f32(&e.nbt, "ang"),
            get_text(&e.nbt, "gl"),
            get_text(&e.nbt, "bsup"),
            get_bes(&e.nbt),
        )
    });
    let Some((run, cb, ang, gl, sp, mut bes)) = state else { return false };
    if run != 1 {
        return false;
    }
    psi_detach(game, pos, &mut bes);
    supports_clear(game, &sp);
    platforms_clear(game, pos);
    let count = bearing_place_back(game, pos, me.axis, &cb, ang, &bes);
    glue_give_back(game, pos, me.axis, &gl, ang);
    let _ = game.native_with_mod_block_entity(pos, |e| {
        bearing_clear(&mut e.nbt);
    });
    game.native_block_entity_sync(pos);
    sfx(game, "create:contraption_disassemble", pos, 0.6, 1.0);
    bearing_said(game, &me, &("put down ".to_string() + &count.to_string() + " blocks"));
    true
}

// A right-click with an empty hand: a running bearing stops, a stopped one takes what is in front of it.
fn bearing_toggle(game: &mut Game<'_>, pos: [i32; 3]) {
    let Some(me) = node_at(game, pos) else { return };
    if bearing_release(game, pos) {
        return;
    }
    match bearing_collect(game, pos, &me) {
        Ok((list, sails)) => {
            let carried = carried_set(pos, &list);
            let gl = glue_boxes_encode(&glue_take(game, pos, &carried));
            let bes = bearing_entities(game, pos, &list);
            bearing_remove(game, pos, &list);
            let _ = game.native_with_mod_block_entity(pos, |e| {
                bearing_fill(&mut e.nbt, &list, sails, &gl, bes);
            });
            game.native_block_entity_sync(pos);
            sfx(game, "create:contraption_assemble", pos, 0.6, 1.0);
            bearing_assembled(game, &me, list.len(), sails);
        }
        Err(why) => bearing_said(game, &me, &("cannot assemble, ".to_string() + &why)),
    }
}

// Each tick of a bearing: the angle adds up while it runs, and a mechanical bearing starts (when it
// begins to turn) or stops (when it ends its turning) its contraption.
fn bearing_tick(game: &mut Game<'_>, pos: [i32; 3], nbt: &mut Compound, me: &Node, old: f32, speed: f32) {
    let run = get_int(nbt, "run", 0) == 1;
    // Create's context.stall: a drill or saw that is breaking a block, or a plate at a storage interface
    // that is still moving items, holds the contraption still; the shaft behind keeps its speed.
    let stalled = run && get_int(nbt, "stl", 0) == 1;
    if run && !stalled {
        let sign = if me.front[me.axis] < 0 { -1.0 } else { 1.0 };
        let ang = (get_f32(nbt, "ang") + speed * 0.3 * sign).rem_euclid(360.0);
        put_f32(nbt, "ang", ang);
    }
    if !run && get_int(nbt, "stl", 0) != 0 {
        put_int(nbt, "stl", 0);
        put_int(nbt, "psb", 0);
        game.native_block_entity_sync(pos);
    }
    if game.serving.is_none() && game.options.dedicated.is_none() {
        return;
    }
    platform_strays(game);
    if run {
        let transferring = psi_drive(game, pos, nbt, me);
        let breaking = actors_drive(game, pos, nbt, me, speed);
        let hold = transferring || breaking;
        if hold != stalled {
            put_int(nbt, "stl", i32::from(hold));
            game.native_block_entity_sync(pos);
        }
        let solid = bearing_platforms(game, pos, nbt, me);
        bearing_supports(game, pos, nbt, me, !solid);
    }
    if me.kind != Kind::Bearing {
        return;
    }
    if !run && speed != 0.0 && old == 0.0 {
        match bearing_collect(game, pos, me) {
            Ok((list, sails)) => {
                let carried = carried_set(pos, &list);
                let gl = glue_boxes_encode(&glue_take(game, pos, &carried));
                let bes = bearing_entities(game, pos, &list);
                bearing_remove(game, pos, &list);
                bearing_fill(nbt, &list, sails, &gl, bes);
                game.native_block_entity_sync(pos);
                sfx(game, "create:contraption_assemble", pos, 0.6, 1.0);
                bearing_assembled(game, me, list.len(), sails);
            }
            Err(why) => bearing_said(game, me, &("cannot assemble, ".to_string() + &why)),
        }
    } else if run && speed == 0.0 && old != 0.0 {
        let cb = get_text(nbt, "cb");
        let gl = get_text(nbt, "gl");
        let sp = get_text(nbt, "bsup");
        let ang = get_f32(nbt, "ang");
        let mut bes = get_bes(nbt);
        psi_detach(game, pos, &mut bes);
        supports_clear(game, &sp);
        platforms_clear(game, pos);
        let count = bearing_place_back(game, pos, me.axis, &cb, ang, &bes);
        glue_give_back(game, pos, me.axis, &gl, ang);
        bearing_clear(nbt);
        game.native_block_entity_sync(pos);
        sfx(game, "create:contraption_disassemble", pos, 0.6, 1.0);
        bearing_said(game, me, &("put down ".to_string() + &count.to_string() + " blocks"));
    }
}


// ---- standing on a contraption ----
// The server keeps an invisible support block under each player who stands on a carried block of a
// contraption that turns about a vertical axis, so walking and jumping feel as on ground, and the
// own window of that player carries them round with a push.
const SUPPORT_BLOCK: &str = "create:contraption_support";
const SUPPORT_LIFE: i32 = 200;
const SUPPORT_REACH: f64 = 24.0;

// The carried block top that `feet` is over (or just above), as the offset of the top in blocks from
// the bearing block, for a contraption turned by `angle` degrees about the vertical axis through the
// bearing. A jump up to a block and a half above still counts, so a support stays under a jump.
fn over_top(blocks: &[[i32; 3]], angle: f64, feet: [f64; 3], origin: [i32; 3]) -> Option<i32> {
    let rx = feet[0] - (f64::from(origin[0]) + 0.5);
    let rz = feet[2] - (f64::from(origin[2]) + 0.5);
    let a = angle.to_radians();
    let lx = rx * a.cos() - rz * a.sin();
    let lz = rx * a.sin() + rz * a.cos();
    let fy = feet[1] - f64::from(origin[1]);
    let mut best: Option<i32> = None;
    for at in blocks {
        let top = at[1] + 1;
        if (lx - f64::from(at[0])).abs() <= 0.8
            && (lz - f64::from(at[2])).abs() <= 0.8
            && fy >= f64::from(top) - 0.3
            && fy <= f64::from(top) + 1.7
            && best.map_or(true, |b| top > b)
        {
            best = Some(top);
        }
    }
    best
}

fn cells_decode(text: &str) -> Vec<[i32; 3]> {
    let mut out = Vec::new();
    for part in text.split(';') {
        let n: Vec<i32> = part.split(',').filter_map(|s| s.parse::<i32>().ok()).collect();
        if n.len() == 3 {
            out.push([n[0], n[1], n[2]]);
        }
    }
    out
}

fn cells_encode(cells: &[[i32; 3]]) -> String {
    let mut text = String::new();
    for (i, c) in cells.iter().enumerate() {
        if i > 0 {
            text.push(';');
        }
        text.push_str(&c[0].to_string());
        text.push(',');
        text.push_str(&c[1].to_string());
        text.push(',');
        text.push_str(&c[2].to_string());
    }
    text
}

fn supports_clear(game: &mut Game<'_>, sp: &str) {
    let dim = game.dim.id().to_string();
    for c in cells_decode(sp) {
        if game.native_block(c) == SUPPORT_BLOCK {
            game.native_set_block(&dim, c, BlockStateId(0), 2);
        }
    }
}

// Server side, each tick of a running bearing: a support under every player standing on its blocks.
fn bearing_supports(game: &mut Game<'_>, pos: [i32; 3], nbt: &mut Compound, me: &Node, enabled: bool) {
    if me.axis != 1 {
        return;
    }
    let dim = game.dim.id().to_string();
    let mut feet: Vec<[f64; 3]> = Vec::new();
    for p in game.native_server_players() {
        let d = [p.position[0] - f64::from(pos[0]), p.position[1] - f64::from(pos[1]), p.position[2] - f64::from(pos[2])];
        if enabled && p.dimension == dim && p.game_mode != 3 && d[0].abs() < SUPPORT_REACH && d[1].abs() < SUPPORT_REACH && d[2].abs() < SUPPORT_REACH {
            feet.push(p.position);
        }
    }
    let old = cells_decode(&get_text(nbt, "bsup"));
    if feet.is_empty() && old.is_empty() {
        return;
    }
    let mut want: Vec<[i32; 3]> = Vec::new();
    if !feet.is_empty() {
        let blocks: Vec<[i32; 3]> = moved_decode(&get_text(nbt, "cb")).iter().map(|m| m.at).collect();
        let ang = f64::from(get_f32(nbt, "ang"));
        for f in &feet {
            if let Some(top) = over_top(&blocks, ang, *f, pos) {
                let c = [f[0].floor() as i32, pos[1] + top - 1, f[2].floor() as i32];
                if !want.contains(&c) {
                    want.push(c);
                }
            }
        }
    }
    for c in &old {
        if !want.contains(c) && game.native_block(*c) == SUPPORT_BLOCK {
            game.native_set_block(&dim, *c, BlockStateId(0), 2);
        }
    }
    let mut held: Vec<[i32; 3]> = Vec::new();
    for c in &want {
        let here = game.native_block(*c);
        if is_air(&here) {
            if let Some(st) = game.pack.assets.registry.default_state(SUPPORT_BLOCK) {
                game.native_set_block(&dim, *c, st, 2);
            }
        } else if here != SUPPORT_BLOCK {
            continue;
        }
        let _ = game.native_with_mod_block_entity(*c, |e| {
            put_int(&mut e.nbt, "ttl", SUPPORT_LIFE);
        });
        held.push(*c);
    }
    put_text(nbt, "bsup", &cells_encode(&held));
}


// ---- solid platforms: invisible shulkers on the carried blocks near a player ----
const PLATFORM_NAME: &str = "create_platform";
const PLATFORM_RANGE: f64 = 5.0;
const PLATFORM_MAX: usize = 48;

// The shulker of each carried block (by its place in the bearing list), for each bearing.
static PLATS: Mutex<Option<HashMap<[i32; 3], HashMap<usize, u32>>>> = Mutex::new(None);

// A point turned by `deg` degrees about the positive direction of `axis`, right-handed (as quarter).
fn rot_about(v: [f64; 3], axis: usize, deg: f64) -> [f64; 3] {
    let a = deg.to_radians();
    let (s, c) = (a.sin(), a.cos());
    match axis {
        0 => [v[0], v[1] * c - v[2] * s, v[1] * s + v[2] * c],
        1 => [v[0] * c + v[2] * s, v[1], -v[0] * s + v[2] * c],
        _ => [v[0] * c - v[1] * s, v[0] * s + v[1] * c, v[2]],
    }
}

// Takes away the shulkers of the bearing at `pos`.
fn platforms_clear(game: &mut Game<'_>, pos: [i32; 3]) {
    let dim = game.dim.id().to_string();
    let ids: Vec<u32> = match PLATS.lock() {
        Ok(mut g) => g
            .as_mut()
            .and_then(|m| m.remove(&pos))
            .map(|h| h.values().copied().collect())
            .unwrap_or_default(),
        Err(_) => Vec::new(),
    };
    for id in ids {
        game.native_remove_mob(&dim, id);
    }
}

// Shulkers of ours that nobody keeps (the game closed while they stood): they were saved with the world.
fn platform_strays(game: &mut Game<'_>) {
    let tracked: HashSet<u32> = match PLATS.lock() {
        Ok(g) => g.as_ref().map(|m| m.values().flat_map(|h| h.values().copied()).collect()).unwrap_or_default(),
        Err(_) => return,
    };
    for m in game.mobs.iter_mut() {
        if !m.removed
            && m.species() == horizon_client::mobs::Species::Shulker
            && m.custom_name.as_deref() == Some(PLATFORM_NAME)
            && !tracked.contains(&m.id)
        {
            m.removed = true;
        }
    }
}

// Server side, each tick of a running bearing: a shulker on each carried block within reach of a player,
// moved to where that block is now. False when shulkers could not be spawned (peaceful).
fn bearing_platforms(game: &mut Game<'_>, pos: [i32; 3], nbt: &mut Compound, me: &Node) -> bool {
    let dim = game.dim.id().to_string();
    let mut feet: Vec<[f64; 3]> = Vec::new();
    for p in game.native_server_players() {
        let d = [p.position[0] - f64::from(pos[0]), p.position[1] - f64::from(pos[1]), p.position[2] - f64::from(pos[2])];
        if p.dimension == dim && p.game_mode != 3 && d[0].abs() < SUPPORT_REACH && d[1].abs() < SUPPORT_REACH && d[2].abs() < SUPPORT_REACH {
            feet.push(p.position);
        }
    }
    let mut want: Vec<(usize, [f64; 3])> = Vec::new();
    if !feet.is_empty() {
        let list = moved_decode(&get_text(nbt, "cb"));
        let ang = f64::from(get_f32(nbt, "ang"));
        let c = [f64::from(pos[0]) + 0.5, f64::from(pos[1]) + 0.5, f64::from(pos[2]) + 0.5];
        let mut scored: Vec<(f64, usize, [f64; 3])> = Vec::new();
        for (i, m) in list.iter().enumerate() {
            let v = rot_about([f64::from(m.at[0]), f64::from(m.at[1]), f64::from(m.at[2])], me.axis, ang);
            let center = [c[0] + v[0], c[1] + v[1], c[2] + v[2]];
            let mut best = f64::MAX;
            for f in &feet {
                let (dx, dy, dz) = (center[0] - f[0], center[1] - (f[1] + 0.9), center[2] - f[2]);
                best = best.min(dx * dx + dy * dy + dz * dz);
            }
            if best <= PLATFORM_RANGE * PLATFORM_RANGE {
                scored.push((best, i, [center[0], center[1] - 0.5, center[2]]));
            }
        }
        scored.sort_by(|a, b| a.0.partial_cmp(&b.0).unwrap_or(std::cmp::Ordering::Equal));
        scored.truncate(PLATFORM_MAX);
        want = scored.into_iter().map(|(_, i, p)| (i, p)).collect();
    }
    let mut have: HashMap<usize, u32> = match PLATS.lock() {
        Ok(g) => g.as_ref().and_then(|m| m.get(&pos).cloned()).unwrap_or_default(),
        Err(_) => HashMap::new(),
    };
    if want.is_empty() && have.is_empty() {
        return true;
    }
    let wanted: HashSet<usize> = want.iter().map(|w| w.0).collect();
    let gone: Vec<usize> = have.keys().filter(|k| !wanted.contains(k)).copied().collect();
    for k in gone {
        if let Some(id) = have.remove(&k) {
            game.native_remove_mob(&dim, id);
        }
    }
    let spawn = NativeSpawn {
        name: Some(PLATFORM_NAME.to_string()),
        no_ai: true,
        invisible: true,
        silent: true,
        invulnerable: true,
        no_gravity: true,
        ..NativeSpawn::default()
    };
    let mut ok = true;
    for (i, p) in &want {
        match have.get(i).copied() {
            Some(id) => {
                if !game.native_teleport_mob(&dim, id, *p) {
                    have.remove(i);
                }
            }
            None => match game.native_spawn_mob(&dim, "minecraft:shulker", *p, &spawn) {
                Some(id) => {
                    if let Some(m) = game.mobs.iter_mut().find(|m| m.id == id) {
                        m.name_visible = false;
                    }
                    have.insert(*i, id);
                }
                None => ok = false,
            },
        }
    }
    if let Ok(mut g) = PLATS.lock() {
        let map = g.get_or_insert_with(HashMap::new);
        if have.is_empty() {
            map.remove(&pos);
        } else {
            map.insert(pos, have);
        }
    }
    ok
}


// ---- the portable storage interface ----
// As in Java (PortableStorageInterfaceBlockEntity and PortableStorageInterfaceMovement of the jar): an
// interface on a contraption looks 1.85 blocks ahead of its face; when that spot, or the block beyond it,
// holds an interface of the world that faces back and is not powered, the two engage. While engaged the
// interface of the world stands for ALL inventories of the contraption: its slots are the slots of the
// chests (barrels, containers of mods) on the contraption one after the other, hoppers and funnels use
// them as any inventory, and what changes is written into the chests. The contraption keeps turning;
// when its interface has not been seen for 2 ticks, or power arrives, they part (the slots empty again).
// The plates run out over a gap of up to 2 blocks, half each, and back in 4 ticks.
const PSI_BLOCK: &str = "create:portable_storage_interface";
const PSI_SLOTS: usize = 108;
const PSI_LOOK: f64 = 1.85;

// One engaged pair: the interface of the world, the inventories of the contraption (key in the carried
// list, name of the block, its slots) and the slots as they were last made equal.
struct PsiLink {
    s: [i32; 3],
    inv: Vec<(usize, String, Vec<Option<ItemStack>>)>,
    last: Vec<Option<ItemStack>>,
    miss: i32,
}

static PSI_LINKS: Mutex<Option<HashMap<([i32; 3], usize), PsiLink>>> = Mutex::new(None);

// The slots of a saved block entity that is an inventory: a chest or barrel kind, or a mod container.
fn psi_slots_of(tag: &Tag) -> Option<Vec<Option<ItemStack>>> {
    use horizon_client::containers::BlockEntity;
    let (_, be) = horizon_client::save::decode_block_entity(tag)?;
    match be {
        BlockEntity::Chest(items) => Some(items),
        BlockEntity::Mod(m) => {
            let m = *m;
            if m.items.is_empty() {
                None
            } else {
                Some(m.items)
            }
        }
        _ => None,
    }
}

// The saved block entity with other slots.
fn psi_with_slots(tag: &Tag, name: &str, items: Vec<Option<ItemStack>>) -> Option<Tag> {
    use horizon_client::containers::BlockEntity;
    let (p, be) = horizon_client::save::decode_block_entity(tag)?;
    let changed = match be {
        BlockEntity::Chest(_) => BlockEntity::Chest(items),
        BlockEntity::Mod(m) => {
            let mut m = *m;
            m.items = items;
            BlockEntity::Mod(Box::new(m))
        }
        _ => return None,
    };
    Some(horizon_client::save::encode_block_entity(p, &changed, name))
}

// All inventories of a contraption, in the order carried.
fn psi_inventories(bes: &Compound, list: &[Moved]) -> Vec<(usize, String, Vec<Option<ItemStack>>)> {
    let mut out = Vec::new();
    for (i, m) in list.iter().enumerate() {
        if let Some(tag) = bes.get(&JavaString::from(i.to_string().as_str())) {
            if let Some(slots) = psi_slots_of(tag) {
                out.push((i, m.name.clone(), slots));
            }
        }
    }
    out
}

// Writes the inventories at `keys` back into the saved block entities.
fn psi_store(bes: &mut Compound, inv: &[(usize, String, Vec<Option<ItemStack>>)], dirty: &[bool]) {
    for (k, (i, name, slots)) in inv.iter().enumerate() {
        if !dirty.get(k).copied().unwrap_or(false) {
            continue;
        }
        let key = JavaString::from(i.to_string().as_str());
        let changed = match bes.get(&key) {
            Some(tag) => psi_with_slots(tag, name, slots.clone()),
            None => None,
        };
        if let Some(tag) = changed {
            bes.insert(key, tag);
        }
    }
}

// What the interface of the world changed since the slots were last made equal goes into the chests.
fn psi_flush(game: &mut Game<'_>, link: &mut PsiLink, bes: &mut Compound) -> bool {
    let Some(cur) = game.native_with_mod_block_entity(link.s, |e| e.items.clone()) else { return false };
    if cur == link.last {
        return false;
    }
    let mut dirty = vec![false; link.inv.len()];
    let mut i = 0;
    for (k, inv) in link.inv.iter_mut().enumerate() {
        for slot in inv.2.iter_mut() {
            if i < cur.len() && i < link.last.len() && cur[i] != link.last[i] {
                *slot = cur[i].clone();
                dirty[k] = true;
            }
            i += 1;
        }
    }
    link.last = cur;
    psi_store(bes, &link.inv, &dirty);
    true
}

// The chests show in the interface of the world; what was lying in its slots goes into the chests, or out on the ground.
fn psi_connect(game: &mut Game<'_>, bpos: [i32; 3], s: [i32; 3], dist: i32, bes: &mut Compound, list: &[Moved]) -> Option<PsiLink> {
    let mut inv = psi_inventories(bes, list);
    let strays: Option<(Vec<Option<ItemStack>>, Vec<ItemStack>)> = game.native_with_mod_block_entity(s, |e| {
        let n = e.items.len();
        let mut left: Vec<ItemStack> = Vec::new();
        let mut i = 0;
        for one in inv.iter_mut() {
            for slot in one.2.iter_mut() {
                if i >= n {
                    break;
                }
                if let Some(st) = e.items[i].take() {
                    if slot.is_none() {
                        *slot = Some(st);
                    } else {
                        left.push(st);
                    }
                }
                e.items[i] = slot.clone();
                i += 1;
            }
        }
        put_int(&mut e.nbt, "con", 1);
        put_int(&mut e.nbt, "dstq", dist);
        (e.items.clone(), left)
    });
    let (last, left) = strays?;
    let at = [f64::from(s[0]) + 0.5, f64::from(s[1]) + 1.0, f64::from(s[2]) + 0.5];
    for st in left {
        game.spawn_item(st, at, [0.0, 0.1, 0.0], 10);
    }
    let link = PsiLink { s, inv, last, miss: 0 };
    let all = vec![true; link.inv.len()];
    psi_store(bes, &link.inv, &all);
    game.native_block_entity_sync(s);
    let _ = bpos;
    Some(link)
}

// The two part: the chests keep the last changes, the slots of the interface of the world empty.
fn psi_disconnect(game: &mut Game<'_>, link: &mut PsiLink, bes: &mut Compound) {
    psi_flush(game, link, bes);
    let total: usize = link.inv.iter().map(|i| i.2.len()).sum();
    let _ = game.native_with_mod_block_entity(link.s, |e| {
        for i in 0..total.min(e.items.len()) {
            e.items[i] = None;
        }
        put_int(&mut e.nbt, "con", 0);
    });
    game.native_block_entity_sync(link.s);
}

// A bearing stops or is taken apart: every pair of it parts first.
fn psi_detach(game: &mut Game<'_>, bpos: [i32; 3], bes: &mut Compound) {
    let mut mine: Vec<(([i32; 3], usize), PsiLink)> = Vec::new();
    if let Ok(mut g) = PSI_LINKS.lock() {
        if let Some(map) = g.as_mut() {
            let keys: Vec<([i32; 3], usize)> = map.keys().filter(|k| k.0 == bpos).copied().collect();
            for k in keys {
                if let Some(l) = map.remove(&k) {
                    mine.push((k, l));
                }
            }
        }
    }
    for (_, mut link) in mine {
        psi_disconnect(game, &mut link, bes);
    }
}

// The interface of the world a moving one at `idx` meets, with the gap in quarters of a block.
fn psi_find(game: &mut Game<'_>, centre: [f64; 3], face: [f64; 3]) -> Option<([i32; 3], i32)> {
    // the nearest axis of its facing, if the facing is within a half of it
    let mut d = [0i32; 3];
    let mut best = 0.0f64;
    let mut axis = 0usize;
    for a in 0..3 {
        if face[a].abs() > best {
            best = face[a].abs();
            axis = a;
        }
    }
    d[axis] = if face[axis] < 0.0 { -1 } else { 1 };
    let off = [face[0] - f64::from(d[0]), face[1] - f64::from(d[1]), face[2] - f64::from(d[2])];
    if (off[0] * off[0] + off[1] * off[1] + off[2] * off[2]).sqrt() > 0.5 {
        return None;
    }
    let look = [centre[0] + face[0] * PSI_LOOK, centre[1] + face[1] * PSI_LOOK, centre[2] + face[2] * PSI_LOOK];
    let p = [look[0].floor() as i32, look[1].floor() as i32, look[2].floor() as i32];
    for i in 0..2 {
        let q = [p[0] + d[0] * i, p[1] + d[1] * i, p[2] + d[2] * i];
        if game.native_block(q) != PSI_BLOCK {
            continue;
        }
        let back = game.native_block_property(q, "facing").and_then(|v| parse_dir(&v));
        if back != Some(neg(d)) {
            continue;
        }
        let powered = game.native_with_mod_block_entity(q, |e| get_int(&e.nbt, "pw", 0)).unwrap_or(1);
        if powered != 0 {
            continue;
        }
        // the gap between the faces: the distance of the centres along the facing, less one block
        let along = ((f64::from(q[0]) + 0.5 - centre[0]) * f64::from(d[0])
            + (f64::from(q[1]) + 0.5 - centre[1]) * f64::from(d[1])
            + (f64::from(q[2]) + 0.5 - centre[2]) * f64::from(d[2]))
        .abs();
        let gap = (along - 1.0).clamp(0.0, 2.0);
        return Some((q, (gap * 100.0).round() as i32));
    }
    None
}

// Each tick of a running bearing: the interfaces it carries look for one of the world, keep their
// pairs alive, and the slots of the pairs are made equal.
// Returns whether the contraption must stand still: Create stalls it when a plate comes to an interface
// and holds it while items move (the transfer timer: 14 on connecting, 20 after each transfer, let go at 4).
fn psi_drive(game: &mut Game<'_>, pos: [i32; 3], nbt: &mut Compound, me: &Node) -> bool {
    let text = get_text(nbt, "cb");
    let have = match PSI_LINKS.lock() {
        Ok(g) => g.as_ref().map(|m| m.keys().any(|k| k.0 == pos)).unwrap_or(false),
        Err(_) => false,
    };
    let was = !get_text(nbt, "psx").is_empty();
    if !text.contains(PSI_BLOCK) && !have && !was {
        return false;
    }
    let mut psb = get_int(nbt, "psb", 0);
    let mut bumped = false;
    let list = moved_decode(&text);
    let ang = f64::from(get_f32(nbt, "ang"));
    let c = [f64::from(pos[0]) + 0.5, f64::from(pos[1]) + 0.5, f64::from(pos[2]) + 0.5];
    let mut bes = get_bes(nbt);
    let mut changed = false;
    // the pairs of this bearing, taken out to work on them
    let mut mine: Vec<(usize, PsiLink)> = Vec::new();
    if let Ok(mut g) = PSI_LINKS.lock() {
        if let Some(map) = g.as_mut() {
            let keys: Vec<([i32; 3], usize)> = map.keys().filter(|k| k.0 == pos).copied().collect();
            for k in keys {
                if let Some(l) = map.remove(&k) {
                    mine.push((k.1, l));
                }
            }
        }
    }
    let mut seen: Vec<usize> = Vec::new();
    for (idx, m) in list.iter().enumerate() {
        if m.name != PSI_BLOCK {
            continue;
        }
        let Some(f) = m.props.iter().find(|(k, _)| k == "facing").and_then(|(_, v)| parse_dir(v)) else { continue };
        let v = rot_about([f64::from(m.at[0]), f64::from(m.at[1]), f64::from(m.at[2])], me.axis, ang);
        let centre = [c[0] + v[0], c[1] + v[1], c[2] + v[2]];
        let face = rot_about([f64::from(f[0]), f64::from(f[1]), f64::from(f[2])], me.axis, ang);
        let Some((q, dist)) = psi_find(game, centre, face) else { continue };
        seen.push(idx);
        match mine.iter().position(|(i, _)| *i == idx) {
            Some(at) if mine[at].1.s == q => {
                mine[at].1.miss = 0;
            }
            Some(at) => {
                let (_, mut old) = mine.remove(at);
                psi_disconnect(game, &mut old, &mut bes);
                changed = true;
                if let Some(l) = psi_connect(game, pos, q, dist, &mut bes, &list) {
                    mine.push((idx, l));
                    psb = 14;
                    bumped = true;
                }
            }
            None => {
                changed = true;
                if let Some(l) = psi_connect(game, pos, q, dist, &mut bes, &list) {
                    mine.push((idx, l));
                    psb = 14;
                    bumped = true;
                }
            }
        }
    }
    // what changed in the interfaces of the world goes into the chests; a pair out of sight for 2 ticks parts
    let mut keep: Vec<(usize, PsiLink)> = Vec::new();
    for (idx, mut link) in mine {
        if !seen.contains(&idx) {
            link.miss += 1;
        }
        let powered = game.native_with_mod_block_entity(link.s, |e| get_int(&e.nbt, "pw", 0)).unwrap_or(1);
        if link.miss >= 2 || powered != 0 {
            psi_disconnect(game, &mut link, &mut bes);
            changed = true;
        } else {
            if psi_flush(game, &mut link, &mut bes) {
                changed = true;
                psb = 20;
                bumped = true;
            }
            keep.push((idx, link));
        }
    }
    if keep.is_empty() {
        psb = 0;
    } else if !bumped && psb > 0 {
        psb -= 1;
    }
    put_int(nbt, "psb", psb);
    // how far each plate of this contraption is out, in quarters of the way (kept for drawing)
    let mut psx = psx_decode(&get_text(nbt, "psx"));
    let linked: Vec<usize> = keep.iter().map(|(i, _)| *i).collect();
    for (i, link) in &keep {
        let dist = game.native_with_mod_block_entity(link.s, |e| get_int(&e.nbt, "dstq", 0)).unwrap_or(0);
        match psx.iter_mut().find(|e| e.0 == *i) {
            Some(e) => {
                e.1 = (e.1 + 1).min(4);
                e.2 = dist;
            }
            None => psx.push((*i, 1, dist)),
        }
    }
    for e in psx.iter_mut() {
        if !linked.contains(&e.0) {
            e.1 -= 1;
        }
    }
    psx.retain(|e| e.1 > 0);
    let psx_text = psx_encode(&psx);
    if psx_text != get_text(nbt, "psx") {
        put_text(nbt, "psx", &psx_text);
        changed = true;
    }
    if let Ok(mut g) = PSI_LINKS.lock() {
        let map = g.get_or_insert_with(HashMap::new);
        for (idx, link) in keep {
            map.insert((pos, idx), link);
        }
    }
    if changed {
        nbt.insert(JavaString::from("bes"), Tag::Compound(bes));
        game.native_block_entity_sync(pos);
    }
    psb > 4
}

// idx,quarters,gap in hundredths; ...
fn psx_encode(list: &[(usize, i32, i32)]) -> String {
    let mut text = String::new();
    for (i, e) in list.iter().enumerate() {
        if i > 0 {
            text.push(';');
        }
        text.push_str(&e.0.to_string());
        text.push(',');
        text.push_str(&e.1.to_string());
        text.push(',');
        text.push_str(&e.2.to_string());
    }
    text
}

fn psx_decode(text: &str) -> Vec<(usize, i32, i32)> {
    let mut out = Vec::new();
    for part in text.split(';') {
        let n: Vec<i32> = part.split(',').filter_map(|s| s.parse::<i32>().ok()).collect();
        if n.len() == 3 && n[0] >= 0 {
            out.push((n[0] as usize, n[1], n[2]));
        }
    }
    out
}

// How far a plate is out, in blocks: the square of its way times half the gap (getExtensionDistance).
fn psi_out(quarters: i32, gap_hundredths: i32) -> f32 {
    let way = quarters.clamp(0, 4) as f32 / 4.0;
    way * way * (gap_hundredths as f32 / 100.0) / 2.0
}

// Each tick of an interface of the world: powered or not, and its plates running out or in.
fn psi_tick(game: &mut Game<'_>, pos: [i32; 3], entity: &mut ModBlockEntity) {
    if get_int(&entity.nbt, "exq", -1) < 0 {
        put_int(&mut entity.nbt, "exq", 0);
    }
    let dim = game.dim.id().to_string();
    let powered = i32::from(game.native_neighbor_signal(&dim, pos) > 0);
    let mut con = get_int(&entity.nbt, "con", 0);
    let mut ex = get_int(&entity.nbt, "exq", 0);
    let mut changed = false;
    // saved while engaged: the chests kept their own copy, so what lies here is only a copy of it
    let linked = match PSI_LINKS.lock() {
        Ok(g) => g.as_ref().map(|m| m.values().any(|l| l.s == pos)).unwrap_or(false),
        Err(_) => false,
    };
    if con == 1 && !linked {
        for slot in entity.items.iter_mut() {
            *slot = None;
        }
        put_int(&mut entity.nbt, "con", 0);
        con = 0;
        changed = true;
    }
    if powered != get_int(&entity.nbt, "pw", 0) {
        put_int(&mut entity.nbt, "pw", powered);
        changed = true;
    }
    let want = if con == 1 { 4 } else { 0 };
    if ex < want {
        ex += 1;
        changed = true;
    } else if ex > want {
        ex -= 1;
        changed = true;
    }
    if changed {
        put_int(&mut entity.nbt, "exq", ex);
        game.native_block_entity_sync(pos);
    }
}

// The plates of an interface of the world: a middle and a top, run out along the facing.
fn psi_submit(game: &Game<'_>, state: BlockStateId, entity: &ModBlockEntity, draw: &mut BlockEntityDraw) {
    let Some(value) = game.native_block_state_property(state, "facing") else { return };
    let f = value.to_string();
    let Some(front) = parse_dir(&f) else { return };
    let out = psi_out(get_int(&entity.nbt, "exq", 0), get_int(&entity.nbt, "dstq", 0));
    let middle = if get_int(&entity.nbt, "pw", 0) == 1 {
        "create:portable_storage_interface_middle_powered_part"
    } else {
        "create:portable_storage_interface_middle_part"
    };
    psi_plates(game, draw, &f, front, middle, out);
    let ex = get_int(&entity.nbt, "exq", 0);
    if ex == 0 || ex == 4 {
        draw.keep();
    }
}

// The middle runs out half as far as the top, as the two parts of a piston.
fn psi_plates(game: &Game<'_>, draw: &mut BlockEntityDraw, facing: &str, front: [i32; 3], middle: &str, out: f32) {
    let step = [front[0] as f32, front[1] as f32, front[2] as f32];
    draw.push();
    draw.translate([step[0] * out * 0.5, step[1] * out * 0.5, step[2] * out * 0.5]);
    game.native_draw_block(draw, middle, &[("facing", facing)]);
    draw.pop();
    draw.push();
    draw.translate([step[0] * out, step[1] * out, step[2] * out]);
    game.native_draw_block(draw, "create:portable_storage_interface_top_part", &[("facing", facing)]);
    draw.pop();
}


// ---- drills and saws on a contraption ----
// As in Java (BlockBreakingMovementBehaviour, DrillMovementBehaviour and SawMovementBehaviour of the jar):
// an actor looks 0.65 blocks ahead of its face; each time that spot is in a new block, and the block can
// be broken, the actor starts on it. It works only while it moves, and not while it moves backwards (its
// motion, in the frame of the contraption, pointing to its back). The speed comes from how fast the actor
// moves: |motion| in blocks per tick x 1000, rounded to steps of 100, over 500, between 1/128 and 16. Each
// time the wait is over the progress goes up by speed / hardness (at least 1) up to 10, and the wait is
// hardness / speed ticks. At 10 the block breaks, and the drops go into the chests of the contraption (or
// out into the world when they are full). The saw cuts logs only, a whole tree at once, and not while it
// points up or down. Not done: the hurt of mobs in front of a drill or saw, and the sounds.
const DRILL_BLOCK: &str = "create:mechanical_drill";
const SAW_BLOCK: &str = "create:mechanical_saw";
const HARVESTER_BLOCK: &str = "create:mechanical_harvester";
// the harvester looks 0.45 ahead of its face (getActiveAreaOffset)
const HARVESTER_REACH: f64 = 0.45;
const ACTOR_REACH: f64 = 0.65;

struct Actor {
    cell: [i32; 3],
    breaking: Option<[i32; 3]>,
    progress: i32,
    wait: i32,
}

static ACTORS: Mutex<Option<HashMap<([i32; 3], usize), Actor>>> = Mutex::new(None);

// getAnimationSpeed of the movement context: the speed of the actor in steps of 100 per block a tick x 1000.
fn actor_anim_speed(motion: f64) -> f32 {
    let length = -motion;
    if length.abs() < 1.0 / 512.0 {
        return 0.0;
    }
    let v = (length * 1000.0 + 100.0 * length.signum()) as i32;
    ((v / 100) * 100) as f32
}

fn actor_break_speed(motion: f64) -> f32 {
    (actor_anim_speed(motion).abs() / 500.0).clamp(1.0 / 128.0, 16.0)
}

// Blocks without a collision shape, which a drill does not break (a plant, a torch, a button...).
fn no_collision(name: &str) -> bool {
    let n = name.strip_prefix("minecraft:").unwrap_or(name);
    n.ends_with("grass") && n != "grass_block"
        || n.contains("fern")
        || n.contains("sapling")
        || n.contains("torch")
        || n.contains("flower")
        || n.ends_with("_tulip")
        || n.ends_with("_button")
        || n.ends_with("_sign")
        || n.ends_with("rail")
        || n.ends_with("vine")
        || n.ends_with("mushroom")
        || matches!(
            n,
            "dandelion" | "poppy" | "blue_orchid" | "allium" | "azure_bluet" | "cornflower" | "lily_of_the_valley"
                | "oxeye_daisy" | "dead_bush" | "sugar_cane" | "lever" | "redstone_wire" | "tripwire" | "cobweb" | "fire"
        )
}

fn falling_block(name: &str) -> bool {
    let n = name.strip_prefix("minecraft:").unwrap_or(name);
    n.ends_with("sand") || n == "gravel" || n.ends_with("concrete_powder") || n.ends_with("anvil") || n == "dragon_egg"
}

// canBreak: not air, a liquid or unbreakable; a drill also needs a collision shape, a saw needs a log.
fn actor_can_break(game: &mut Game<'_>, p: [i32; 3], saw: bool) -> bool {
    let state = game.world.block(p[0], p[1], p[2]);
    let facts = game.res.facts().get(state).clone();
    let name = facts.name.to_string();
    if is_air(&name) || facts.hardness < 0.0 || matches!(name.as_str(), "minecraft:water" | "minecraft:lava" | "minecraft:bubble_column") {
        return false;
    }
    if saw {
        is_log(&name)
    } else {
        !no_collision(&name)
    }
}

// Puts a stack into the chests of a contraption; what does not fit is returned.
fn bes_insert(bes: &mut Compound, list: &[Moved], stack: ItemStack) -> Option<ItemStack> {
    let mut inv = psi_inventories(bes, list);
    let mut left = stack;
    let mut dirty = vec![false; inv.len()];
    for (k, one) in inv.iter_mut().enumerate() {
        for slot in one.2.iter_mut() {
            if left.count == 0 {
                break;
            }
            match slot {
                Some(have) => {
                    if have.item == left.item && have.damage == left.damage && have.extra == left.extra && have.count < 64 {
                        let put = (64 - have.count).min(left.count);
                        have.count += put;
                        left.count -= put;
                        dirty[k] = true;
                    }
                }
                None => {
                    *slot = Some(left.clone());
                    left.count = 0;
                    dirty[k] = true;
                }
            }
        }
        if left.count == 0 {
            break;
        }
    }
    psi_store(bes, &inv, &dirty);
    if left.count == 0 {
        None
    } else {
        Some(left)
    }
}

// The tree a saw cut into, as Create's TreeCutter finds it: the logs from the one cut (upwards and sideways, so
// branches come with the trunk), then the leaves that hang on them, followed by their distance property (a leaf at
// distance n touches one at n - 1, and the logs are at 0). Logs come first in the list.
fn tree_blocks(game: &mut Game<'_>, start: [i32; 3]) -> Vec<[i32; 3]> {
    let mut seen: HashSet<[i32; 3]> = HashSet::new();
    seen.insert(start);
    let mut stack = vec![start];
    let mut logs: Vec<[i32; 3]> = Vec::new();
    while let Some(p) = stack.pop() {
        logs.push(p);
        if logs.len() >= 500 {
            break;
        }
        for dx in -1..=1 {
            for dy in 0..=1 {
                for dz in -1..=1 {
                    let q = [p[0] + dx, p[1] + dy, p[2] + dz];
                    if seen.contains(&q) {
                        continue;
                    }
                    let st = game.world.block(q[0], q[1], q[2]);
                    let nm = game.res.facts().get(st).name.to_string();
                    if is_log(&nm) {
                        seen.insert(q);
                        stack.push(q);
                    }
                }
            }
        }
    }
    let mut leaves: Vec<[i32; 3]> = Vec::new();
    let mut depth: HashMap<[i32; 3], i32> = HashMap::new();
    let mut frontier: Vec<[i32; 3]> = logs.clone();
    for l in logs.iter() {
        depth.insert(*l, 0);
    }
    while let Some(p) = frontier.pop() {
        if leaves.len() >= 700 {
            break;
        }
        let here = depth.get(&p).copied().unwrap_or(0);
        for d in DIRS.iter() {
            let q = add3(p, *d);
            if depth.contains_key(&q) {
                continue;
            }
            let st = game.world.block(q[0], q[1], q[2]);
            let nm = game.res.facts().get(st).name.to_string();
            if !nm.ends_with("_leaves") {
                continue;
            }
            let dist = game.native_block_property(q, "distance").and_then(|v| v.to_string().parse::<i32>().ok()).unwrap_or(here + 1);
            if dist == here + 1 && dist <= 7 {
                depth.insert(q, dist);
                leaves.push(q);
                frontier.push(q);
            }
        }
    }
    logs.extend(leaves);
    logs
}

// Breaks one block for an actor: its drops go into the chests of the contraption, else into the world.
fn actor_destroy(game: &mut Game<'_>, p: [i32; 3], bes: &mut Compound, list: &[Moved], into_chests: bool, fx: bool) {
    let state = game.world.block(p[0], p[1], p[2]);
    let drops = game.block_loot_at(p, state, None);
    let dim = game.dim.id().to_string();
    if game.native_set_block(&dim, p, BlockStateId(0), 3) {
        if fx {
            game.destroy_particles(p, state);
            let brk = game.res.facts().get(state).sounds.break_sound.to_string();
            block_sfx(game, &brk, p, 1.0, 0.8);
        }
        for d in drops {
            if &*d.item == "minecraft:air" {
                continue;
            }
            let rest = if into_chests { bes_insert(bes, list, d) } else { Some(d) };
            if let Some(r) = rest {
                game.pop_resource(p, r);
            }
        }
    }
}


// ---- the mechanical harvester: a contraption actor that cuts what is ripe in the cell it comes to ----

fn harvest_plain(name: &str) -> String {
    name.strip_prefix("minecraft:").unwrap_or(name).to_string()
}

// CropBlock in Java.
fn harvest_crop_block(n: &str) -> bool {
    matches!(n, "wheat" | "carrots" | "potatoes" | "beetroots" | "torchflower_crop")
}

// GrowingPlantBlock in Java.
fn harvest_growing(n: &str) -> bool {
    matches!(
        n,
        "kelp" | "kelp_plant" | "weeping_vines" | "weeping_vines_plant" | "twisting_vines" | "twisting_vines_plant" | "cave_vines" | "cave_vines_plant"
    )
}

// BushBlock in Java: flowers, grasses, saplings, roots, fungi and the crops that are not CropBlock.
fn harvest_bush(n: &str) -> bool {
    n.ends_with("_sapling")
        || n.ends_with("_tulip")
        || n.ends_with("_roots")
        || matches!(
            n,
            "dandelion"
                | "poppy"
                | "blue_orchid"
                | "allium"
                | "azure_bluet"
                | "oxeye_daisy"
                | "cornflower"
                | "lily_of_the_valley"
                | "wither_rose"
                | "torchflower"
                | "sunflower"
                | "lilac"
                | "rose_bush"
                | "peony"
                | "pitcher_plant"
                | "short_grass"
                | "grass"
                | "tall_grass"
                | "fern"
                | "large_fern"
                | "dead_bush"
                | "red_mushroom"
                | "brown_mushroom"
                | "crimson_fungus"
                | "warped_fungus"
                | "nether_sprouts"
                | "sweet_berry_bush"
                | "nether_wart"
                | "melon_stem"
                | "pumpkin_stem"
                | "pitcher_crop"
                | "seagrass"
                | "tall_seagrass"
        )
}

// An empty collision shape, as the harvester asks it.
fn harvest_open(name: &str, n: &str) -> bool {
    no_collision(name) || harvest_bush(n) || harvest_growing(n) || n == "sugar_cane"
}

fn harvest_age(game: &mut Game<'_>, p: [i32; 3], name: &str) -> Option<(u32, u32)> {
    let st = game.world.block(p[0], p[1], p[2]);
    let v = game.native_block_state_property(st, "age").map(|a| a.to_string())?.parse::<u32>().ok()?;
    let max = game.pack.assets.registry.property_values(name, "age").len().saturating_sub(1) as u32;
    Some((v, max))
}

// HarvesterMovementBehaviour.isValidCrop with the default config (partially grown crops stay, replanting on).
fn harvest_valid_crop(game: &mut Game<'_>, p: [i32; 3], name: &str, n: &str) -> bool {
    if harvest_crop_block(n) {
        return matches!(harvest_age(game, p, name), Some((a, m)) if a == m);
    }
    if harvest_open(name, n) || n == "cocoa" {
        return matches!(harvest_age(game, p, name), Some((a, m)) if a == m);
    }
    false
}

// HarvesterMovementBehaviour.isValidOther.
fn harvest_valid_other(game: &mut Game<'_>, p: [i32; 3], name: &str, n: &str) -> bool {
    if harvest_crop_block(n) {
        return false;
    }
    if n == "sugar_cane" || n.ends_with("_leaves") {
        return true;
    }
    if n == "cocoa" {
        return matches!(harvest_age(game, p, name), Some((2, _)));
    }
    if !harvest_open(name, n) {
        return false;
    }
    if harvest_growing(n) {
        return true;
    }
    if harvest_age(game, p, name).is_some() {
        return false;
    }
    harvest_bush(n)
}

// The item whose block this is: the one a drop of is eaten to replant.
fn harvest_seed(n: &str) -> String {
    let item = match n {
        "wheat" => "wheat_seeds",
        "carrots" => "carrot",
        "potatoes" => "potato",
        "beetroots" => "beetroot_seeds",
        "sweet_berry_bush" => "sweet_berries",
        "cocoa" => "cocoa_beans",
        "torchflower_crop" => "torchflower_seeds",
        "melon_stem" => "melon_seeds",
        "pumpkin_stem" => "pumpkin_seeds",
        other => other,
    };
    format!("minecraft:{}", item)
}

// visitNewPosition: cut what is ripe (leaves with shears), replant what can be, keep what it drops in the
// chests of the contraption or let it fall. True when something was cut.
fn harvester_visit(game: &mut Game<'_>, cell: [i32; 3], bes: &mut Compound, list: &[Moved], into_chests: bool) -> bool {
    let state = game.world.block(cell[0], cell[1], cell[2]);
    let facts = game.res.facts().get(state).clone();
    let name = facts.name.to_string();
    let n = harvest_plain(&name);
    if is_air(&name) || n == "fire" {
        return false;
    }
    if !(harvest_valid_crop(game, cell, &name, &n) || harvest_valid_other(game, cell, &name, &n)) {
        return false;
    }
    let leaves = n.ends_with("_leaves");
    let shears = dep_stack("minecraft:shears", 1, 0);
    let drops = if leaves { game.block_loot_at(cell, state, Some(&shears)) } else { game.block_loot_at(cell, state, None) };
    // the cut state (cutCrop): crops and stems start over, berry bushes go back to 1, cane and vines go
    let keep_block = harvest_crop_block(&n) || n == "sweet_berry_bush" || (!harvest_growing(&n) && n != "sugar_cane" && (harvest_open(&name, &n) || n == "cocoa") && harvest_age(game, cell, &name).is_some());
    if fan_rand() < 0.45 {
        game.destroy_particles(cell, state);
        sfx(game, &facts.sounds.break_sound, cell, 1.0, 0.8);
    }
    if keep_block {
        let age = if n == "sweet_berry_bush" { "1" } else { "0" };
        game.native_set_block_property(cell, "age", age);
    } else {
        let wet = matches!(n.as_str(), "kelp" | "kelp_plant" | "seagrass" | "tall_seagrass");
        if wet {
            dep_put_block(game, cell, "minecraft:water");
        } else {
            let dim = game.dim.id().to_string();
            game.native_set_block(&dim, cell, BlockStateId(0), 3);
        }
    }
    let seed = harvest_seed(&n);
    let mut seeded = false;
    for mut d in drops {
        if &*d.item == "minecraft:air" {
            continue;
        }
        if !seeded && &*d.item == seed.as_str() {
            seeded = true;
            d.count -= 1;
            if d.count == 0 {
                continue;
            }
        }
        let rest = if into_chests { bes_insert(bes, list, d) } else { Some(d) };
        if let Some(r) = rest {
            game.pop_resource(cell, r);
        }
    }
    true
}

// Where an actor cuts now: the block 0.65 ahead of its face, how fast it moves, and whether a saw points up or
// down. None while it stands still or moves backwards (its motion, as the contraption sees it, pointing to its back).
struct ActorLook {
    cell: [i32; 3],
    len: f64,
    motion: [f64; 3],
    vertical: bool,
}

fn actor_look(m: &Moved, bearing: [i32; 3], axis: usize, ang: f64, prev: f64) -> Option<ActorLook> {
    let f = m.props.iter().find(|(k, _)| k == "facing").and_then(|(_, v)| parse_dir(v))?;
    let local = [f64::from(m.at[0]), f64::from(m.at[1]), f64::from(m.at[2])];
    let now = rot_about(local, axis, ang);
    let before = rot_about(local, axis, prev);
    let motion = [now[0] - before[0], now[1] - before[1], now[2] - before[2]];
    let len = (motion[0] * motion[0] + motion[1] * motion[1] + motion[2] * motion[2]).sqrt();
    if len < 1e-6 {
        return None;
    }
    let rel = rot_about(motion, axis, -ang);
    let back = neg(f);
    let dot = (rel[0] * f64::from(back[0]) + rel[1] * f64::from(back[1]) + rel[2] * f64::from(back[2])) / len;
    if dot > 0.875 {
        return None;
    }
    let face = rot_about([f64::from(f[0]), f64::from(f[1]), f64::from(f[2])], axis, ang);
    let mut best = 0usize;
    for a in 1..3 {
        if face[a].abs() > face[best].abs() {
            best = a;
        }
    }
    let c = [f64::from(bearing[0]) + 0.5, f64::from(bearing[1]) + 0.5, f64::from(bearing[2]) + 0.5];
    let reach = if m.name == HARVESTER_BLOCK { HARVESTER_REACH } else { ACTOR_REACH };
    let area = [
        c[0] + now[0] + face[0] * reach,
        c[1] + now[1] + face[1] * reach,
        c[2] + now[2] + face[2] * reach,
    ];
    let cell = [area[0].floor() as i32, area[1].floor() as i32, area[2].floor() as i32];
    Some(ActorLook { cell, len, motion, vertical: best == 1 })
}

// Java hurts what stands in a cell that is not a redstone conductor: a full opaque block is one, the rest is not.
fn cell_free(game: &mut Game<'_>, cell: [i32; 3]) -> bool {
    let st = game.world.block(cell[0], cell[1], cell[2]);
    let facts = game.res.facts().get(st).clone();
    !(facts.full_collision && facts.solid_render)
}

// The damage of a drill or saw: 6 x speed^0.4 + 1, from 2 to 10 (BlockBreakingMovementBehaviour.damageEntities).
fn actor_damage(len: f64) -> f32 {
    ((6.0 * len.powf(0.4)) + 1.0).clamp(2.0, 10.0) as f32
}

// Hurts and throws the mobs standing in a cell a drill or saw has just come to (not the shulkers that hold a
// contraption up). The throw is throwEntity: the motion plus a lift of a quarter of it, 4 at most, added to the
// speed of the mob.
fn actor_hurt(game: &mut Game<'_>, cell: [i32; 3], len: f64, motion: [f64; 3]) {
    use horizon_client::mobs::{Damage, DamageKind, Species};
    let damage = actor_damage(len);
    let mut b = [motion[0], motion[1] + len / 4.0, motion[2]];
    let bl = (b[0] * b[0] + b[1] * b[1] + b[2] * b[2]).sqrt();
    if bl > 4.0 {
        for v in b.iter_mut() {
            *v *= 4.0 / bl;
        }
    }
    for m in game.mobs.iter_mut() {
        if m.removed || !m.alive() || m.species() == Species::Shulker {
            continue;
        }
        let inside = m.position.x > f64::from(cell[0]) - 0.3
            && m.position.x < f64::from(cell[0]) + 1.3
            && m.position.z > f64::from(cell[2]) - 0.3
            && m.position.z < f64::from(cell[2]) + 1.3
            && m.position.y > f64::from(cell[1]) - 1.8
            && m.position.y < f64::from(cell[1]) + 1.0;
        if !inside {
            continue;
        }
        m.damage(damage, Damage::of(DamageKind::Generic));
        m.velocity.x += b[0];
        m.velocity.y += b[1];
        m.velocity.z += b[2];
        m.needs_sync = true;
    }
}

// Each tick of a running bearing: the drills and saws it carries break what is in front of them.
// Returns whether a drill or saw is mid-break, which holds the contraption (Create stalls it from the moment
// the actor finds a breakable block until the block is gone).
fn actors_drive(game: &mut Game<'_>, pos: [i32; 3], nbt: &mut Compound, me: &Node, speed: f32) -> bool {
    let text = get_text(nbt, "cb");
    if !text.contains(DRILL_BLOCK) && !text.contains(SAW_BLOCK) && !text.contains(HARVESTER_BLOCK) {
        if let Ok(mut g) = ACTORS.lock() {
            if let Some(m) = g.as_mut() {
                m.retain(|k, _| k.0 != pos);
            }
        }
        if !get_text(nbt, "crk").is_empty() {
            put_text(nbt, "crk", "");
            game.native_block_entity_sync(pos);
        }
        return false;
    }
    let list = moved_decode(&text);
    let ang = f64::from(get_f32(nbt, "ang"));
    let sign = if me.front[me.axis] < 0 { -1.0 } else { 1.0 };
    let prev = ang - f64::from(speed) * 0.3 * sign;
    let into_chests = !match PSI_LINKS.lock() {
        Ok(g) => g.as_ref().map(|m| m.keys().any(|k| k.0 == pos)).unwrap_or(false),
        Err(_) => false,
    };
    let mut bes = get_bes(nbt);
    let mut stored = false;
    let mut mine: HashMap<usize, Actor> = HashMap::new();
    if let Ok(mut g) = ACTORS.lock() {
        if let Some(m) = g.as_mut() {
            let keys: Vec<([i32; 3], usize)> = m.keys().filter(|k| k.0 == pos).copied().collect();
            for k in keys {
                if let Some(a) = m.remove(&k) {
                    mine.insert(k.1, a);
                }
            }
        }
    }
    for (idx, m) in list.iter().enumerate() {
        if m.name == HARVESTER_BLOCK {
            let actor = mine.entry(idx).or_insert(Actor { cell: [i32::MIN; 3], breaking: None, progress: 0, wait: 0 });
            let Some(look) = actor_look(m, pos, me.axis, ang, prev) else { continue };
            if look.cell != actor.cell {
                actor.cell = look.cell;
                if harvester_visit(game, look.cell, &mut bes, &list, into_chests) {
                    stored = true;
                }
            }
            continue;
        }
        let saw = m.name == SAW_BLOCK;
        if !saw && m.name != DRILL_BLOCK {
            continue;
        }
        let actor = mine.entry(idx).or_insert(Actor { cell: [i32::MIN; 3], breaking: None, progress: 0, wait: 0 });
        let id = drill_id([pos[0], pos[1] + (idx as i32) * 7919, pos[2]]);
        let Some(look) = actor_look(m, pos, me.axis, ang, prev) else { continue };
        let len = look.len;
        if saw && look.vertical {
            // a saw that points up or down in the world does not cut
            if let Some(b) = actor.breaking.take() {
                game.destroy_block_progress(id, b, -1);
            }
            actor.progress = 0;
            continue;
        }
        let cell = look.cell;
        if cell != actor.cell {
            actor.cell = cell;
            if cell_free(game, cell) {
                actor_hurt(game, cell, len, look.motion);
            }
            if actor_can_break(game, cell, saw) {
                // a new block in front: the crack of the old one is dropped
                if let Some(old) = actor.breaking {
                    if old != cell {
                        game.destroy_block_progress(id, old, -1);
                        actor.progress = 0;
                        actor.wait = 0;
                    }
                }
                actor.breaking = Some(cell);
            } else {
                if let Some(old) = actor.breaking.take() {
                    game.destroy_block_progress(id, old, -1);
                }
                actor.progress = 0;
            }
        }
        let Some(target) = actor.breaking else { continue };
        // tickBreaker
        actor.wait -= 1;
        if actor.wait + 1 > 0 {
            // between two stages the crack is shown again every tick, so it stays on the block as with the drill and saw blocks
            if actor.progress > 0 {
                game.destroy_block_progress(id, target, actor.progress.clamp(1, 10) - 1);
            }
            continue;
        }
        let state = game.world.block(target[0], target[1], target[2]);
        let facts = game.res.facts().get(state).clone();
        if !actor_can_break(game, target, saw) {
            if actor.progress != 0 {
                game.destroy_block_progress(id, target, -1);
            }
            actor.progress = 0;
            actor.breaking = None;
            actor.wait = 0;
            continue;
        }
        // a saw breaks as the saw block does (the same speed, the same pause between crack stages); a drill by its movement
        let hardness = if saw { facts.hardness.max(0.05) } else { facts.hardness };
        let break_speed = if saw { (speed.abs() / 100.0).clamp(1.0 / 128.0, 16.0) } else { actor_break_speed(len) };
        let step = ((break_speed / hardness) as i32).clamp(1, (10 - actor.progress).max(1));
        actor.progress += step;
        let heard = [f64::from(target[0]) + 0.5, f64::from(target[1]) + 0.5, f64::from(target[2]) + 0.5];
        // the hit sound of the sound group of the block itself (volume 0.25, pitch 1, as Java)
        let hit = facts.sounds.hit.to_string();
        let _ = game.native_play_local_sound(&hit, heard, 0.25, 1.0, 0);
        if saw && is_log(&facts.name.to_string()) {
            let _ = game.native_play_local_sound("create:saw_activate_wood", heard, 0.2, 1.1, 0);
        }
        if actor.progress >= 10 {
            game.destroy_block_progress(id, target, -1);
            // a column of falling blocks above goes first
            let mut top = target;
            loop {
                let up = [top[0], top[1] + 1, top[2]];
                let above = game.world.block(up[0], up[1], up[2]);
                let nm = game.res.facts().get(above).name.to_string();
                if falling_block(&nm) {
                    top = up;
                } else {
                    break;
                }
            }
            let at_top = game.world.block(top[0], top[1], top[2]);
            let start = game.res.facts().get(at_top).name.to_string();
            if saw && is_log(&start) {
                for (n, p) in tree_blocks(game, top).into_iter().enumerate() {
                    actor_destroy(game, p, &mut bes, &list, into_chests, n < 12 || n % 10 == 0);
                }
            } else {
                actor_destroy(game, top, &mut bes, &list, into_chests, true);
            }
            stored = true;
            actor.breaking = None;
            actor.progress = 0;
            actor.wait = 0;
        } else {
            actor.wait = if saw { ((hardness / break_speed) as i32).max(2) } else { (hardness / break_speed) as i32 };
            game.destroy_block_progress(id, target, actor.progress.clamp(1, 10) - 1);
        }
    }
    // the cracks in front of the drills and saws, drawn by the bearing: x,y,z,stage;...
    let mut cracks: Vec<(usize, [i32; 3], i32)> = mine
        .iter()
        .filter_map(|(i, a)| match a.breaking {
            Some(b) if a.progress > 0 => Some((*i, b, a.progress.clamp(1, 10))),
            _ => None,
        })
        .collect();
    cracks.sort_by_key(|c| c.0);
    let crk: Vec<String> = cracks.iter().map(|c| format!("{},{},{},{}", c.1[0], c.1[1], c.1[2], c.2)).collect();
    let crk = crk.join(";");
    if crk != get_text(nbt, "crk") {
        put_text(nbt, "crk", &crk);
        game.native_block_entity_sync(pos);
    }
    let holding = mine.iter().any(|(i, a)| a.breaking.is_some() && list.get(*i).map(|m| m.name == DRILL_BLOCK || m.name == SAW_BLOCK).unwrap_or(false));
    if let Ok(mut g) = ACTORS.lock() {
        let map = g.get_or_insert_with(HashMap::new);
        for (idx, a) in mine {
            map.insert((pos, idx), a);
        }
    }
    if stored {
        nbt.insert(JavaString::from("bes"), Tag::Compound(bes));
        game.native_block_entity_sync(pos);
    }
    holding
}

// A support that nobody keeps alive (the bearing was unloaded or the game closed) goes away by itself.
fn support_tick(game: &mut Game<'_>, pos: [i32; 3], entity: &mut ModBlockEntity) {
    let ttl = get_int(&entity.nbt, "ttl", SUPPORT_LIFE) - 1;
    if ttl <= 0 {
        if game.serving.is_some() || game.options.dedicated.is_some() {
            let dim = game.dim.id().to_string();
            game.native_set_block(&dim, pos, BlockStateId(0), 2);
        }
        return;
    }
    put_int(&mut entity.nbt, "ttl", ttl);
}

// The window of a player on a turning contraption: a push each tick that carries them round with it.
// A push is added to their speed and ground friction takes part of it each tick, so a push of 0.454 of
// the platform step keeps them still on it.
pub fn client_tick(game: &mut Game<'_>) {
    if !game.native_window() {
        return;
    }
    fx_tick(game);
    fan_client(game);
    glue_fx(game);
    belt_preview_fx(game);
    let Some(p) = game.native_player() else { return };
    glue_prune(game, [p.x, p.y, p.z]);
    let mut kick = [0.0f32; 3];
    let mut any = false;
    if let Ok(mut guard) = SHOWN.lock() {
        if let Some(map) = guard.as_mut() {
            for (pos, sh) in map.iter_mut() {
                if sh.fresh <= 0 {
                    continue;
                }
                sh.fresh -= 1;
                if any || sh.axis != 1 {
                    continue;
                }
                let offsets: Vec<[i32; 3]> = sh.blocks.iter().map(|m| m.at).collect();
                if let Some(top) = over_top(&offsets, sh.angle, [p.x, p.y, p.z], *pos) {
                    if p.y - f64::from(pos[1]) - f64::from(top) <= 0.3 {
                        let omega = sh.speed * 0.3 * sh.sign * std::f64::consts::PI / 180.0;
                        let rx = p.x - (f64::from(pos[0]) + 0.5);
                        let rz = p.z - (f64::from(pos[2]) + 0.5);
                        kick[0] = (omega * rz * 0.454) as f32;
                        kick[2] = (-omega * rx * 0.454) as f32;
                        any = true;
                    }
                }
            }
        }
    }
    // a drill or saw that comes to a new cell with the player in it: hurt and thrown, as Java does a player
    let mut hurt: Option<(f32, [f32; 3])> = None;
    if let Ok(mut guard) = SHOWN.lock() {
        if let Some(map) = guard.as_mut() {
            for (pos, sh) in map.iter_mut() {
                if sh.fresh <= 0 || sh.speed == 0.0 {
                    continue;
                }
                let prev = sh.angle - sh.speed * 0.3 * sh.sign;
                for (idx, m) in sh.blocks.iter().enumerate() {
                    let saw = m.name == SAW_BLOCK;
                    if !saw && m.name != DRILL_BLOCK {
                        continue;
                    }
                    let Some(look) = actor_look(m, *pos, sh.axis, sh.angle, prev) else { continue };
                    if saw && look.vertical {
                        continue;
                    }
                    let before = sh.cells.insert(idx, look.cell);
                    if before == Some(look.cell) {
                        continue;
                    }
                    let c = look.cell;
                    let inside = p.x > f64::from(c[0]) - 0.3
                        && p.x < f64::from(c[0]) + 1.3
                        && p.z > f64::from(c[2]) - 0.3
                        && p.z < f64::from(c[2]) + 1.3
                        && p.y > f64::from(c[1]) - 1.8
                        && p.y < f64::from(c[1]) + 1.0;
                    if inside && cell_free(game, c) {
                        // thrown along the motion with a lift of a quarter of it, 4 at most (throwEntity)
                        let mut b = [look.motion[0], look.motion[1] + look.len / 4.0, look.motion[2]];
                        let bl = (b[0] * b[0] + b[1] * b[1] + b[2] * b[2]).sqrt();
                        if bl > 4.0 {
                            for v in b.iter_mut() {
                                *v *= 4.0 / bl;
                            }
                        }
                        hurt = Some((actor_damage(look.len), [b[0] as f32, b[1] as f32, b[2] as f32]));
                    }
                }
            }
        }
    }
    if let Some((amount, boost)) = hurt {
        game.hurt_player_by("minecraft:generic", amount);
        game.native_push_player(boost);
    }
    if any {
        game.native_push_player(kick);
    }
    if let Some(push) = belt_ride(game, [p.x, p.y, p.z]) {
        game.native_push_player(push);
    }
}

// A player on a level belt is carried along its line at the speed of the belt, and nudged towards the middle of it
// across, so that the edge does not drop them (Create's BeltMovementHandler).
fn belt_ride(game: &mut Game<'_>, at: [f64; 3]) -> Option<[f32; 3]> {
    let cell = [at[0].floor() as i32, at[1].floor() as i32, at[2].floor() as i32];
    let top = at[1] - f64::from(cell[1]);
    if !(0.5..=1.05).contains(&top) || game.native_block(cell) != "create:belt" {
        return None;
    }
    if game.native_block_property(cell, "slope").map(|v| v.to_string() != "horizontal").unwrap_or(true) {
        return None;
    }
    let front = parse_dir(&game.native_block_property(cell, "facing")?.to_string())?;
    let speed = game.native_with_mod_block_entity(cell, |e| get_f32(&e.nbt, "speed"))?;
    if speed.abs() < 1.0 {
        return None;
    }
    let line = axis_of(front);
    let across = if line == 0 { 2 } else { 0 };
    let sign = (if speed > 0.0 { 1.0f32 } else { -1.0 }) * belt_flip(front);
    // the belt carries an item by speed/480 blocks a tick; 0.454 makes up for the friction of the ground
    let along = speed.abs() / 480.0 * sign * 0.454;
    let mut push = [0.0f32; 3];
    push[line] = along * front[line] as f32;
    let off = (at[across] - f64::from(cell[across]) - 0.5) as f32;
    if off.abs() > 0.2 {
        push[across] = -off.signum() * (off.abs() - 0.2) * 0.12;
    }
    Some(push)
}

// Where a bearing draws, for culling: its own block and as far as its carried blocks reach round it.
pub fn bounds(
    pos: [i32; 3],
    block: &str,
    entity: &ModBlockEntity,
    bounds: &mut [f32; 6],
) {
    if block == ARM_BLOCK {
        *bounds = [-3.0, -3.0, -3.0, 4.0, 4.0, 4.0];
        return;
    }
    if !matches!(block, "create:mechanical_bearing" | "create:windmill_bearing") || get_int(&entity.nbt, "run", 0) != 1 {
        return;
    }
    let radius = match SHOWN.lock() {
        Ok(guard) => guard.as_ref().and_then(|m| m.get(&pos).map(|s| s.radius)).unwrap_or(24.0),
        Err(_) => 24.0,
    };
    let e = radius.ceil() + 2.0;
    *bounds = [-e, -e, -e, 1.0 + e, 1.0 + e, 1.0 + e];
}

// ---- the deployer ----
// A deployer holds one stack and, on a shaft turning it, reaches out in steps: waiting, expanding, retracting.
// At the end of the reach it acts on the block two steps in front of it. Keys: dpunch (1 punch), dst (0 waiting,
// 1 expanding, 2 retracting), dt (timer), dre (reach), dpow (1 locked by redstone), dfb (1 fist bump),
// dh and dhd (held stack and its wear), dinv (what it picked up), dov (overflow that funnels take out), dfi (filter),
// dbx dby dbz dbp (block being broken).

const DEPLOYER: &str = "create:deployer";

fn deployer_timer_speed(speed: f32) -> i32 {
    if speed == 0.0 {
        0
    } else {
        (speed.abs() * 2.0).clamp(8.0, 512.0) as i32
    }
}

fn is_air_name(name: &str) -> bool {
    name == "minecraft:air" || name == "minecraft:cave_air" || name == "minecraft:void_air"
}

fn dep_held(nbt: &Compound) -> Option<(String, u32)> {
    pair_list(nbt, "dh").into_iter().next()
}

fn dep_dmg(nbt: &Compound) -> u32 {
    get_int(nbt, "dhd", 0).max(0) as u32
}

fn dep_set(nbt: &mut Compound, held: Option<(String, u32)>, damage: u32) {
    let keep = held.is_some();
    match held {
        Some(h) => pair_store(nbt, "dh", &[h]),
        None => pair_store(nbt, "dh", &[]),
    }
    put_int(nbt, "dhd", if keep { damage as i32 } else { 0 });
}

fn dep_filter(nbt: &Compound) -> String {
    pair_list(nbt, "dfi").into_iter().next().map(|e| e.0).unwrap_or_default()
}

fn dep_passes(nbt: &Compound, item: &str) -> bool {
    let f = dep_filter(nbt);
    f.is_empty() || f == item
}

fn dep_max_stack(game: &Game<'_>, item: &str) -> u32 {
    game.res.items().get(item).map(|i| i.max_stack).unwrap_or(64).max(1)
}

fn dep_max_damage(game: &Game<'_>, item: &str) -> u32 {
    game.res.items().get(item).map(|i| i.max_damage).unwrap_or(0)
}

fn dep_stack(item: &str, count: u32, damage: u32) -> ItemStack {
    ItemStack { item: Arc::from(item), count, damage, extra: None }
}

// Inventory.add of the fake player: onto the held stack when it is the same, then into a free slot.
fn dep_pick_up(game: &Game<'_>, nbt: &mut Compound, item: &str, count: u32) {
    let mut left = count;
    if let Some((h, c)) = dep_held(nbt) {
        if h == item && dep_dmg(nbt) == 0 {
            let room = dep_max_stack(game, item).saturating_sub(c);
            let put = room.min(left);
            if put > 0 {
                dep_set(nbt, Some((h, c + put)), 0);
                left -= put;
            }
        }
    }
    if left > 0 {
        let mut inv = pair_list(nbt, "dinv");
        let max = dep_max_stack(game, item);
        while left > 0 && inv.len() < 36 {
            let mut done = false;
            for e in inv.iter_mut() {
                if e.0 == item && e.1 < max {
                    let put = (max - e.1).min(left);
                    e.1 += put;
                    left -= put;
                    done = true;
                    if left == 0 {
                        break;
                    }
                }
            }
            if left > 0 && !done {
                let put = left.min(max);
                inv.push((item.to_string(), put));
                left -= put;
            }
        }
        pair_store(nbt, "dinv", &inv);
    }
}

// Takes one item off the held stack the way DeployerHandler does after a use: a keeping recipe leaves it, a
// tool wears one point, anything else shrinks and leaves its container behind.
fn dep_consume(game: &mut Game<'_>, pos: [i32; 3], nbt: &mut Compound, keep: bool) {
    if keep {
        return;
    }
    let Some((item, count)) = dep_held(nbt) else { return };
    let dmg = dep_dmg(nbt);
    let max = dep_max_damage(game, &item);
    if max > 0 {
        if dmg + 1 >= max {
            if count <= 1 {
                dep_set(nbt, None, 0);
            } else {
                dep_set(nbt, Some((item, count - 1)), 0);
            }
        } else {
            dep_set(nbt, Some((item, count)), dmg + 1);
        }
    } else {
        let remainder = game.res.items().get(item.as_str()).and_then(|i| i.remainder.clone());
        if count <= 1 {
            dep_set(nbt, None, 0);
            if let Some(r) = remainder {
                dep_set(nbt, Some((r, 1)), 0);
            }
        } else {
            dep_set(nbt, Some((item, count - 1)), dmg);
            if let Some(r) = remainder {
                dep_pick_up(game, nbt, &r, 1);
            }
        }
    }
    if dep_held(nbt).is_none() {
        sfx(game, "minecraft:entity.item.break", pos, 0.25, 1.0);
    } else {
        sfx(game, "minecraft:entity.item.pickup", pos, 0.25, 0.75);
    }
}

struct Deploy {
    outs: Vec<(String, u32, f32)>,
    keep: bool,
}

fn deploy_read(j: &serde_json::Value, keep: bool) -> Deploy {
    let mut outs: Vec<(String, u32, f32)> = Vec::new();
    if let Some(rs) = j.get("results").and_then(|v| v.as_array()) {
        for o in rs {
            let id = o.get("id").and_then(|v| v.as_str()).or_else(|| o.get("item").and_then(|v| v.as_str()));
            let Some(id) = id else { continue };
            let count = o.get("count").and_then(|v| v.as_u64()).unwrap_or(1) as u32;
            let chance = o.get("chance").and_then(|v| v.as_f64()).unwrap_or(1.0) as f32;
            outs.push((id.to_string(), count.max(1), chance));
        }
    }
    Deploy { outs, keep }
}

// Sequenced assembly: a stack in the middle of a recipe is the transitional item with its step in the name
// (create:incomplete_precision_mechanism_s3 has done three steps).
fn seq_state(item: &str) -> Option<(String, usize)> {
    let (base, n) = item.rsplit_once("_s")?;
    let n: usize = n.parse().ok()?;
    Some((base.to_string(), n))
}

// The sequenced assembly recipe a stack belongs to and the step it waits for.
fn seq_find(game: &Game<'_>, item: &str) -> Option<(serde_json::Value, usize)> {
    let st = seq_state(item);
    for r in game.native_recipes_of_type("create:sequenced_assembly") {
        let j: &serde_json::Value = &r.json;
        let trans = j.get("transitional_item").and_then(|v| v.get("id")).and_then(|v| v.as_str()).unwrap_or("");
        match &st {
            Some((base, n)) => {
                if base.as_str() == trans {
                    return Some((j.clone(), *n));
                }
            }
            None => {
                if let Some(ing) = j.get("ingredient") {
                    if ingredient_has(game, ing, item) {
                        return Some((j.clone(), 0));
                    }
                }
            }
        }
    }
    None
}

fn seq_step(j: &serde_json::Value, step: usize) -> Option<&serde_json::Value> {
    let seq = j.get("sequence")?.as_array()?;
    if seq.is_empty() {
        return None;
    }
    seq.get(step % seq.len())
}

// SequencedAssemblyRecipe.rollResult: one of the results, by weight.
fn seq_roll(j: &serde_json::Value) -> (String, u32) {
    let list: Vec<&serde_json::Value> = j.get("results").and_then(|v| v.as_array()).map(|a| a.iter().collect()).unwrap_or_default();
    let chance = |o: &serde_json::Value| o.get("chance").and_then(|v| v.as_f64()).unwrap_or(1.0) as f32;
    let total: f32 = list.iter().map(|o| chance(o)).sum();
    let mut number = fan_rand() * total;
    let mut last: (String, u32) = ("minecraft:air".to_string(), 1);
    for o in list {
        let id = o.get("id").and_then(|v| v.as_str()).or_else(|| o.get("item").and_then(|v| v.as_str())).unwrap_or("minecraft:air");
        let count = o.get("count").and_then(|v| v.as_u64()).unwrap_or(1) as u32;
        last = (id.to_string(), count.max(1));
        number -= chance(o);
        if number < 0.0 {
            return last;
        }
    }
    last
}

// SequencedAssemblyRecipe.advance: what the stack becomes after the step it waited for.
fn seq_advance(j: &serde_json::Value, step: usize) -> (String, u32) {
    let len = j.get("sequence").and_then(|v| v.as_array()).map(|a| a.len()).unwrap_or(1).max(1);
    let loops = j.get("loops").and_then(|v| v.as_u64()).unwrap_or(1) as usize;
    if (step + 1) / len >= loops {
        return seq_roll(j);
    }
    let trans = j.get("transitional_item").and_then(|v| v.get("id")).and_then(|v| v.as_str()).unwrap_or("");
    (format!("{}_s{}", trans, step + 1), 1)
}

// DeployerBlockEntity.getRecipe: sandpaper polishing for a sheet of sandpaper, then deploying recipes, then
// item application recipes.
fn deploy_rec(game: &Game<'_>, target: &str, held: &str) -> Option<Deploy> {
    let sand = serde_json::json!({ "tag": "create:sandpaper" });
    if ingredient_has(game, &sand, held) {
        for r in game.native_recipes_of_type("create:sandpaper_polishing") {
            let j: &serde_json::Value = &r.json;
            let Some(ings) = j.get("ingredients").and_then(|v| v.as_array()) else { continue };
            if ings.len() == 1 && ingredient_has(game, &ings[0], target) {
                return Some(deploy_read(j, false));
            }
        }
    }
    if let Some((j, step)) = seq_find(game, target) {
        if let Some(st) = seq_step(&j, step) {
            if st.get("type").and_then(|v| v.as_str()) == Some("create:deploying") {
                if let Some(ings) = st.get("ingredients").and_then(|v| v.as_array()) {
                    if ings.len() == 2 && ingredient_has(game, &ings[1], held) {
                        let keep = st.get("keep_held_item").and_then(|v| v.as_bool()).unwrap_or(false);
                        let (item, count) = seq_advance(&j, step);
                        return Some(Deploy { outs: vec![(item, count, 1.0)], keep });
                    }
                }
            }
        }
    }
    for kind in ["create:deploying", "create:item_application"] {
        for r in game.native_recipes_of_type(kind) {
            let j: &serde_json::Value = &r.json;
            let Some(ings) = j.get("ingredients").and_then(|v| v.as_array()) else { continue };
            if ings.len() != 2 || !ingredient_has(game, &ings[0], target) || !ingredient_has(game, &ings[1], held) {
                continue;
            }
            let keep = j.get("keep_held_item").and_then(|v| v.as_bool()).unwrap_or(false);
            return Some(deploy_read(j, keep));
        }
    }
    None
}

fn deploy_rolled(rec: &Deploy) -> Vec<(String, u32)> {
    let mut out: Vec<(String, u32)> = Vec::new();
    for (id, count, chance) in &rec.outs {
        if *chance >= 1.0 || fan_rand() < *chance {
            out.push((id.clone(), *count));
        }
    }
    out
}

// The item a deployer above a belt or a depot works on: on a belt the one held in the middle of the piece, on
// a depot any stack with a recipe.
fn deploy_pick(game: &mut Game<'_>, p: [i32; 3], held: &str) -> Option<(usize, Deploy)> {
    if let Some(items) = belt_items_at(game, p) {
        for (i, b) in items.iter().enumerate() {
            if (b.p - 0.5).abs() > 0.03 {
                continue;
            }
            if let Some(d) = deploy_rec(game, &b.item, held) {
                return Some((i, d));
            }
        }
        return None;
    }
    if game.native_block(p) == DEPOT_BLOCK {
        let list = depot_list(&game.native_with_mod_block_entity(p, |e| e.nbt.clone())?);
        for (i, st) in list.iter().enumerate() {
            if let Some(d) = deploy_rec(game, &st.0, held) {
                return Some((i, d));
            }
        }
    }
    None
}

// Runs the recipe picked by `deploy_pick`: one item of the stack becomes the results; the rest of the stack
// stays held and the results move on.
fn deploy_apply(game: &mut Game<'_>, p: [i32; 3], index: usize, rec: &Deploy) {
    let top = [f64::from(p[0]) + 0.5, f64::from(p[1]) + 1.0, f64::from(p[2]) + 0.5];
    let rolled = deploy_rolled(rec);
    if let Some(mut v) = belt_items_at(game, p) {
        if index >= v.len() {
            return;
        }
        let (moving, at) = (v[index].moving, v[index].p);
        let mut rest = rolled.into_iter();
        if v[index].count > 1 {
            v[index].count -= 1;
        } else if let Some(first) = rest.next() {
            v[index].item = first.0;
            v[index].count = first.1;
        } else {
            v.remove(index);
        }
        for (item, count) in rest {
            v.push(BeltItem { item, count, p: (at + 0.04).min(1.0), moving, pt: 0, pm: 0 });
        }
        let _ = game.native_with_mod_block_entity(p, move |e| belt_store(&mut e.nbt, &v));
        game.native_block_entity_sync(p);
        return;
    }
    let Some(nbt) = game.native_with_mod_block_entity(p, |e| e.nbt.clone()) else { return };
    let mut list = depot_list(&nbt);
    if index >= list.len() {
        return;
    }
    let mut spill: Vec<(String, u32)> = Vec::new();
    if list[index].1 > 1 {
        list[index].1 -= 1;
    } else {
        list.remove(index);
    }
    for r in rolled {
        if stacks_add(&mut list, &r.0, r.1, DEPOT_SLOTS) < r.1 {
            spill.push(r);
        }
    }
    let _ = game.native_with_mod_block_entity(p, move |e| depot_store(&mut e.nbt, &list));
    game.native_block_entity_sync(p);
    for (item, count) in spill {
        game.spawn_item(stack_of(&item, count), top, [0.0, 0.15, 0.0], 10);
    }
}

// Whether a belt piece holds an item still in the middle for the deployer two steps above it.
// BeltDeployerCallbacks: it holds while the hand is empty, or while a recipe waits and the hand is busy or free.
fn deployer_holds(game: &mut Game<'_>, belt: [i32; 3], item: &str) -> bool {
    let above = [belt[0], belt[1] + 2, belt[2]];
    if game.native_block(above) != DEPLOYER {
        return false;
    }
    let down = game.native_block_property(above, "facing").map(|v| v == "down").unwrap_or(false);
    if !down {
        return false;
    }
    let Some(nbt) = game.native_with_mod_block_entity(above, |e| e.nbt.clone()) else { return false };
    if get_f32(&nbt, "speed") == 0.0 || get_int(&nbt, "dpunch", 0) == 1 {
        return false;
    }
    let Some((held, _)) = dep_held(&nbt) else { return true };
    if deploy_rec(game, item, &held).is_none() {
        return false;
    }
    get_int(&nbt, "dst", 0) != 0 || get_int(&nbt, "dpow", 0) == 0
}

fn deployer_belt_below(game: &mut Game<'_>, target: [i32; 3]) -> bool {
    let name = game.native_block(target);
    name == "create:belt" || name == DEPOT_BLOCK
}

// DeployerHandler.shouldActivate.
fn deployer_should_activate(game: &mut Game<'_>, nbt: &Compound, front: [i32; 3], target: [i32; 3]) -> bool {
    let Some((item, _)) = dep_held(nbt) else { return true };
    let at = game.native_block(target);
    let is_block = game.res.items().get(item.as_str()).map(|i| i.block.is_some()).unwrap_or(false);
    if is_block && item == at {
        return false;
    }
    if front == [0, -1, 0] && deployer_belt_below(game, target) {
        return false;
    }
    true
}

// The hand reaches out 1 block along the ray from 1.5 to 2.5 steps; it stops at what the ray meets.
fn deployer_reach(game: &Game<'_>, pos: [i32; 3], front: [i32; 3]) -> f32 {
    let axis = axis_of(front);
    let c = [f64::from(pos[0]) + 0.5, f64::from(pos[1]) + 0.5, f64::from(pos[2]) + 0.5];
    let mut origin = c;
    for a in 0..3 {
        origin[a] += f64::from(front[a]) * (1.5 - 3.0 / 16.0);
    }
    let target = [pos[0] + front[0] * 2, pos[1] + front[1] * 2, pos[2] + front[2] * 2];
    let mut best = 1.0f64;
    for b in game.outline_boxes(target) {
        let mut inside = true;
        for a in 0..3 {
            if a != axis && (origin[a] < b[a] - 1e-9 || origin[a] > b[a + 3] + 1e-9) {
                inside = false;
            }
        }
        if !inside {
            continue;
        }
        let enter = if front[axis] > 0 { b[axis] - origin[axis] } else { origin[axis] - b[axis + 3] };
        let enter = enter.max(0.0);
        if enter < best {
            best = enter;
        }
    }
    (0.5 + best.min(0.75)) as f32
}

fn deployer_place(game: &mut Game<'_>, pos: [i32; 3], front: [i32; 3], nbt: &mut Compound, target: [i32; 3]) -> bool {
    use horizon_core::geometry::Vec3;
    use horizon_world::level::{PlaceContext, PlaceOutcome};
    let Some((item, _)) = dep_held(nbt) else { return false };
    let is_block = game.res.items().get(item.as_str()).map(|i| i.block.is_some()).unwrap_or(false);
    if !is_block {
        return false;
    }
    let yaw = match front {
        [0, 0, 1] => 0.0f32,
        [-1, 0, 0] => 90.0,
        [0, 0, -1] => 180.0,
        [1, 0, 0] => 270.0,
        _ => 0.0,
    };
    let pitch = if front[1] < 0 {
        90.0f32
    } else if front[1] > 0 {
        -90.0
    } else {
        0.0
    };
    let face = direction_of(neg(front));
    let ctx = PlaceContext {
        clicked_pos: BlockPos::new(target[0], target[1], target[2]),
        face,
        hit: Vec3::new(
            f64::from(target[0]) + 0.5 - f64::from(front[0]) * 0.5,
            f64::from(target[1]) + 0.5 - f64::from(front[1]) * 0.5,
            f64::from(target[2]) + 0.5 - f64::from(front[2]) * 0.5,
        ),
        inside: false,
        yaw,
        pitch,
        sneaking: false,
        item: item.clone(),
        can_use_game_master_blocks: false,
    };
    let outcome = game.with_level(|b, level, ticks| b.place_block(level, ticks, &ctx));
    let PlaceOutcome::Placed { pos: placed, state } = outcome else {
        let _ = game.process_level_events();
        return false;
    };
    let at = [placed.x, placed.y, placed.z];
    let stack = stack_of(&item, 1);
    let Ok(state) = game.apply_item_block_state(at, state, &stack) else { return false };
    let name = game.res.facts().get(state).name.clone();
    if let Some(entity) = game.new_block_entity(&name) {
        game.world.block_entities.insert((at[0], at[1], at[2]), entity);
        game.apply_placed_item(at, &stack, false);
    }
    let _ = game.process_level_events();
    dep_consume(game, pos, nbt, false);
    true
}

// An item application recipe on the block in front: the block turns into the first result.
fn deployer_apply_world(game: &mut Game<'_>, pos: [i32; 3], nbt: &mut Compound, target: [i32; 3]) -> bool {
    let Some((held, _)) = dep_held(nbt) else { return false };
    let state = game.world.block(target[0], target[1], target[2]);
    let name = game.res.facts().get(state).name.to_string();
    let mut found: Option<Deploy> = None;
    for r in game.native_recipes_of_type("create:item_application") {
        let j: &serde_json::Value = &r.json;
        let Some(ings) = j.get("ingredients").and_then(|v| v.as_array()) else { continue };
        if ings.len() == 2 && ingredient_has(game, &ings[0], &name) && ingredient_has(game, &ings[1], &held) {
            found = Some(deploy_read(j, j.get("keep_held_item").and_then(|v| v.as_bool()).unwrap_or(false)));
            break;
        }
    }
    let Some(rec) = found else { return false };
    let rolled = deploy_rolled(&rec);
    let mut it = rolled.into_iter();
    let Some(first) = it.next() else { return false };
    let Some(base) = game.pack.assets.registry.default_state(&first.0) else { return false };
    let dim = game.dim.id().to_string();
    let _ = game.native_set_block(&dim, target, BlockStateId(0), 3);
    if game.native_set_block(&dim, target, base, 3) {
        if let Some(axis) = game.native_block_state_property(state, "axis") {
            let axis = axis.to_string();
            game.native_set_block_property(target, "axis", &axis);
        }
    }
    let at = [f64::from(target[0]) + 0.5, f64::from(target[1]) + 0.5, f64::from(target[2]) + 0.5];
    for (item, count) in it {
        game.spawn_item(stack_of(&item, count), at, [0.0, 0.1, 0.0], 10);
    }
    sfx(game, "minecraft:block.copper.break", target, 1.0, 1.45);
    dep_consume(game, pos, nbt, rec.keep);
    true
}

// Levers, doors, buttons and the like answer a deployer click as they answer a player.
fn deployer_block_use(game: &mut Game<'_>, front: [i32; 3], target: [i32; 3], item: Option<&str>) -> bool {
    use horizon_core::geometry::Vec3;
    let name = game.res.facts().get(game.world.block(target[0], target[1], target[2])).name.to_string();
    let n = name.strip_prefix("minecraft:").unwrap_or(&name);
    let usable = n == "lever"
        || n == "bell"
        || n == "note_block"
        || n == "repeater"
        || n == "comparator"
        || n == "daylight_detector"
        || n.ends_with("_button")
        || n.ends_with("_door")
        || n.ends_with("_trapdoor")
        || n.ends_with("_fence_gate");
    if !usable {
        return false;
    }
    let face = direction_of(neg(front));
    let hit = Vec3::new(
        f64::from(target[0]) + 0.5 - f64::from(front[0]) * 0.5,
        f64::from(target[1]) + 0.5 - f64::from(front[1]) * 0.5,
        f64::from(target[2]) + 0.5 - f64::from(front[2]) * 0.5,
    );
    let yaw = match front {
        [0, 0, 1] => 0.0f32,
        [-1, 0, 0] => 90.0,
        [0, 0, -1] => 180.0,
        [1, 0, 0] => 270.0,
        _ => 0.0,
    };
    let pitch = if front[1] < 0 {
        90.0f32
    } else if front[1] > 0 {
        -90.0
    } else {
        0.0
    };
    let player = horizon_world::level::PlayerContext { yaw, pitch, may_build: true, can_eat: true, game_master: false };
    let item = item.map(|i| i.to_string());
    let result = game.with_level(|b, level, ticks| {
        b.use_item_on(level, ticks, BlockPos::new(target[0], target[1], target[2]), face, hit, player, item.as_deref())
    });
    let _ = game.process_level_events();
    result.consumes_action()
}

// Mobs struck by a deployer: what they drop within a short while goes into its inventory.
static DEP_KILLS: Mutex<Vec<([i32; 3], [f64; 3], u64, Vec<u32>)>> = Mutex::new(Vec::new());

fn deployer_watch_kill(game: &mut Game<'_>, pos: [i32; 3], center: [f64; 3]) {
    let dim = game.dim.id().to_string();
    let lo = [center[0] - 4.0, center[1] - 4.0, center[2] - 4.0];
    let hi = [center[0] + 4.0, center[1] + 4.0, center[2] + 4.0];
    let seen: Vec<u32> = game.native_item_entities(&dim, lo, hi).iter().map(|e| e.id).collect();
    let until = u64::from(game.ticks) + 60;
    if let Ok(mut k) = DEP_KILLS.lock() {
        k.retain(|e| e.0 != pos || e.1 != center);
        k.push((pos, center, until, seen));
    }
}

fn deployer_collect_loot(game: &mut Game<'_>, pos: [i32; 3], nbt: &mut Compound) {
    let now = u64::from(game.ticks);
    let mut mine: Vec<([f64; 3], Vec<u32>)> = Vec::new();
    if let Ok(mut k) = DEP_KILLS.lock() {
        k.retain(|e| e.2 > now || e.0 != pos);
        for e in k.iter() {
            if e.0 == pos {
                mine.push((e.1, e.3.clone()));
            }
        }
    }
    if mine.is_empty() {
        return;
    }
    let dim = game.dim.id().to_string();
    let mut taken: Vec<u32> = Vec::new();
    for (c, seen) in &mine {
        let lo = [c[0] - 4.0, c[1] - 4.0, c[2] - 4.0];
        let hi = [c[0] + 4.0, c[1] + 4.0, c[2] + 4.0];
        for e in game.native_item_entities(&dim, lo, hi) {
            if seen.contains(&e.id) || taken.contains(&e.id) || e.stack.extra.is_some() {
                continue;
            }
            taken.push(e.id);
            dep_pick_up(game, nbt, &e.stack.item, e.stack.count);
            let mut empty = e.stack.clone();
            empty.count = 0;
            let _ = game.native_set_item_entity(&dim, e.id, empty);
        }
    }
    if !taken.is_empty() {
        if let Ok(mut k) = DEP_KILLS.lock() {
            for e in k.iter_mut() {
                if e.0 == pos {
                    e.3.extend(taken.iter().copied());
                }
            }
        }
    }
}

// One held item becomes another (a filled bucket for an empty one and back).
fn dep_swap(game: &mut Game<'_>, nbt: &mut Compound, new: &str) {
    let Some((item, count)) = dep_held(nbt) else { return };
    if count <= 1 {
        dep_set(nbt, None, 0);
    } else {
        dep_set(nbt, Some((item, count - 1)), 0);
    }
    dep_pick_up(game, nbt, new, 1);
}

fn dep_put_block(game: &mut Game<'_>, at: [i32; 3], name: &str) -> bool {
    let Some(state) = game.pack.assets.registry.default_state(name) else { return false };
    let dim = game.dim.id().to_string();
    game.native_set_block(&dim, at, state, 3)
}

fn dep_is_source(game: &Game<'_>, at: [i32; 3], fluid: &str) -> bool {
    game.res.facts().get(game.world.block(at[0], at[1], at[2])).name.to_string() == fluid
        && game.native_block_property(at, "level").as_deref() == Some("0")
}

// Item uses the engine ties to the real player, done here for the common ones: buckets, hoes, shovels, axes
// and flint and steel. The click lands on the block two steps in front; things are placed beside the deployer.
fn deployer_use_item(game: &mut Game<'_>, pos: [i32; 3], front: [i32; 3], nbt: &mut Compound, target: [i32; 3]) -> bool {
    let Some((item, _)) = dep_held(nbt) else { return false };
    let near = [pos[0] + front[0], pos[1] + front[1], pos[2] + front[2]];
    let tname = game.res.facts().get(game.world.block(target[0], target[1], target[2])).name.to_string();
    let nname = game.res.facts().get(game.world.block(near[0], near[1], near[2])).name.to_string();
    let above = [target[0], target[1] + 1, target[2]];
    let above_air = is_air_name(&game.native_block(above));
    let plain = |n: &str| n.strip_prefix("minecraft:").unwrap_or(n).to_string();
    let t = plain(&tname);
    let tool = plain(&item);
    // buckets
    if tool == "water_bucket" || tool == "lava_bucket" {
        let fluid = if tool == "water_bucket" { "minecraft:water" } else { "minecraft:lava" };
        let at = if is_air_name(&nname) {
            near
        } else if is_air_name(&tname) {
            target
        } else {
            return false;
        };
        if !dep_put_block(game, at, fluid) {
            return false;
        }
        let snd = if tool == "water_bucket" { "minecraft:item.bucket.empty" } else { "minecraft:item.bucket.empty_lava" };
        sfx(game, snd, at, 1.0, 1.0);
        dep_swap(game, nbt, "minecraft:bucket");
        return true;
    }
    if tool == "bucket" {
        for at in [near, target] {
            for (fluid, full) in [("minecraft:water", "minecraft:water_bucket"), ("minecraft:lava", "minecraft:lava_bucket")] {
                if dep_is_source(game, at, fluid) && dep_put_block(game, at, "minecraft:air") {
                    let snd = if fluid == "minecraft:water" { "minecraft:item.bucket.fill" } else { "minecraft:item.bucket.fill_lava" };
                    sfx(game, snd, at, 1.0, 1.0);
                    dep_swap(game, nbt, full);
                    return true;
                }
            }
        }
        return false;
    }
    if tool == "flint_and_steel" {
        if is_air_name(&tname) || !is_air_name(&nname) {
            return false;
        }
        if !dep_put_block(game, near, "minecraft:fire") {
            return false;
        }
        sfx(game, "minecraft:item.flintandsteel.use", near, 1.0, 1.0 + (fan_rand() - fan_rand()) * 0.2);
        dep_consume(game, pos, nbt, false);
        return true;
    }
    if tool.ends_with("_hoe") && front[1] != 1 && above_air {
        let to = match t.as_str() {
            "dirt" | "grass_block" | "dirt_path" => Some("minecraft:farmland"),
            "coarse_dirt" | "rooted_dirt" => Some("minecraft:dirt"),
            _ => None,
        };
        if let Some(to) = to {
            if dep_put_block(game, target, to) {
                sfx(game, "minecraft:item.hoe.till", target, 1.0, 1.0);
                dep_consume(game, pos, nbt, false);
                return true;
            }
        }
        return false;
    }
    if tool.ends_with("_shovel") && front[1] != 1 && above_air {
        if matches!(t.as_str(), "grass_block" | "dirt" | "podzol" | "coarse_dirt" | "mycelium" | "rooted_dirt")
            && dep_put_block(game, target, "minecraft:dirt_path")
        {
            sfx(game, "minecraft:item.shovel.flatten", target, 1.0, 1.0);
            dep_consume(game, pos, nbt, false);
            return true;
        }
        return false;
    }
    if tool.ends_with("_axe") && !t.starts_with("stripped_") {
        let stripped = if t.ends_with("_log") || t.ends_with("_wood") || t.ends_with("_stem") || t.ends_with("_hyphae") || t == "bamboo_block" {
            Some(format!("minecraft:stripped_{}", t))
        } else {
            None
        };
        if let Some(name) = stripped {
            let state = game.world.block(target[0], target[1], target[2]);
            let axis = game.native_block_state_property(state, "axis").map(|a| a.to_string());
            if dep_put_block(game, target, &name) {
                if let Some(a) = axis {
                    game.native_set_block_property(target, "axis", &a);
                }
                sfx(game, "minecraft:item.axe.strip", target, 1.0, 1.0);
                dep_consume(game, pos, nbt, false);
                return true;
            }
        }
    }
    deployer_use_like_dispenser(game, pos, front, nbt)
}

// Bone meal, shears, brushes, honeycomb, spawn eggs, bottles, boats, carts and the like: the engine already
// has these for a dispenser, acting on the block in front, so the deployer borrows them. A dispenser also
// puffs smoke and clicks. What it left is what the deployer holds; an unchanged stack means nothing happened.
fn deployer_use_like_dispenser(game: &mut Game<'_>, pos: [i32; 3], front: [i32; 3], nbt: &mut Compound) -> bool {
    let Some((item, count)) = dep_held(nbt) else { return false };
    let dmg = dep_dmg(nbt);
    let n = item.strip_prefix("minecraft:").unwrap_or(&item).to_string();
    let ok = matches!(n.as_str(), "bone_meal" | "shears" | "brush" | "honeycomb" | "glass_bottle" | "armor_stand")
        || n.ends_with("_spawn_egg")
        || n.ends_with("_boat")
        || n.ends_with("_raft")
        || n.ends_with("minecart")
        || n.ends_with("_bucket");
    if !ok || n == "milk_bucket" {
        return false;
    }
    let stack = dep_stack(&item, count, dmg);
    let Ok(left) = game.dispense_item((pos[0], pos[1], pos[2]), direction_of(front), stack) else { return false };
    match left {
        Some(l) => {
            if l.count == count && l.damage == dmg && &*l.item == item.as_str() {
                return false;
            }
            dep_set(nbt, Some((l.item.to_string(), l.count)), l.damage);
        }
        None => dep_set(nbt, None, 0),
    }
    true
}

// What one swing of the reach does at the block two steps in front.
fn deployer_activate(game: &mut Game<'_>, pos: [i32; 3], front: [i32; 3], nbt: &mut Compound) {
    use horizon_client::mobs::{Damage, DamageKind};
    let target = [pos[0] + front[0] * 2, pos[1] + front[1] * 2, pos[2] + front[2] * 2];
    if front == [0, -1, 0] && deployer_belt_below(game, target) {
        return;
    }
    let punch = get_int(nbt, "dpunch", 0) == 1;
    let held = dep_held(nbt);
    let lo = [f64::from(target[0]), f64::from(target[1]), f64::from(target[2])];
    let corner_lo = horizon_core::geometry::Vec3::new(lo[0], lo[1], lo[2]);
    let corner_hi = horizon_core::geometry::Vec3::new(lo[0] + 1.0, lo[1] + 1.0, lo[2] + 1.0);
    let mut mobs: Vec<usize> = Vec::new();
    for i in 0..game.mobs.len() {
        let m = &game.mobs[i];
        if m.removed || !m.alive() || !m.bounds().intersects_corners(corner_lo, corner_hi) {
            continue;
        }
        mobs.push(i);
    }
    if punch {
        if !mobs.is_empty() {
            let i = mobs[(fan_rand() * mobs.len() as f32) as usize % mobs.len()];
            let bonus = held.as_ref().and_then(|h| game.res.items().get(h.0.as_str()).map(|x| x.attack_damage)).unwrap_or(0.0);
            let mc = game.mobs[i].bounds().center();
            let c = [mc.x, mc.y, mc.z];
            deployer_watch_kill(game, pos, c);
            game.mobs[i].damage(1.0 + bonus, Damage::of(DamageKind::PlayerAttack));
            return;
        }
        deployer_mine(game, pos, nbt, target, held.as_ref().map(|h| h.0.clone()));
        return;
    }
    if !mobs.is_empty() {
        return;
    }
    if deployer_block_use(game, front, target, held.as_ref().map(|h| h.0.as_str())) {
        return;
    }
    let Some((item, _)) = held else { return };
    if deployer_apply_world(game, pos, nbt, target) {
        return;
    }
    let edible = game.res.items().get(item.as_str()).map(|i| i.food.is_some() && i.block.is_none()).unwrap_or(false);
    if edible {
        dep_consume(game, pos, nbt, false);
        return;
    }
    if deployer_use_item(game, pos, front, nbt, target) {
        return;
    }
    deployer_place(game, pos, front, nbt, target);
}

// Punch mode on a block: the wear builds up with each swing until the block gives way.
fn deployer_mine(game: &mut Game<'_>, pos: [i32; 3], nbt: &mut Compound, target: [i32; 3], held: Option<String>) {
    let state = game.world.block(target[0], target[1], target[2]);
    let facts = game.res.facts().get(state).clone();
    let name = facts.name.to_string();
    let id = drill_id(pos);
    let empty = is_air_name(&name) || name == "minecraft:water" || name == "minecraft:lava";
    if empty || facts.hardness < 0.0 {
        put_f32(nbt, "dbp", 0.0);
        nbt.remove(&JavaString::from("dbx"));
        game.destroy_block_progress(id, target, -1);
        return;
    }
    let was = [get_int(nbt, "dbx", i32::MIN), get_int(nbt, "dby", i32::MIN), get_int(nbt, "dbz", i32::MIN)];
    if was != target {
        put_int(nbt, "dbx", target[0]);
        put_int(nbt, "dby", target[1]);
        put_int(nbt, "dbz", target[2]);
        put_f32(nbt, "dbp", 0.0);
    }
    let at = [f64::from(target[0]) + 0.5, f64::from(target[1]) + 0.5, f64::from(target[2]) + 0.5];
    let hit = facts.sounds.hit.to_string();
    let hit = if hit.contains(':') { hit } else { String::from("minecraft:") + &hit };
    let _ = game.native_play_local_sound(&hit, at, 0.25, 1.0, 0);
    let stack = held.as_ref().map(|h| stack_of(h, 1));
    let speed = game.res.items().mining_speed(stack.as_ref(), &name);
    let harvest = !facts.requires_tool || game.res.items().correct_for_drops(stack.as_ref(), &name);
    let divisor = if harvest { 30.0 } else { 100.0 };
    let step = if facts.hardness == 0.0 { 1.0 } else { speed / facts.hardness / divisor } * 16.0;
    let total = get_f32(nbt, "dbp") + step;
    if total >= 1.0 {
        put_f32(nbt, "dbp", 0.0);
        nbt.remove(&JavaString::from("dbx"));
        game.destroy_block_progress(id, target, -1);
        let drops = if harvest { game.block_loot_at(target, state, None) } else { Vec::new() };
        let dim = game.dim.id().to_string();
        if game.native_set_block(&dim, target, BlockStateId(0), 3) {
            game.destroy_particles(target, state);
            let brk = game.res.facts().get(state).sounds.break_sound.to_string();
            block_sfx(game, &brk, target, 1.0, 0.8);
            for d in drops {
                if &*d.item != "minecraft:air" {
                    dep_pick_up(game, nbt, &d.item, d.count);
                }
            }
        }
    } else {
        put_f32(nbt, "dbp", total);
        game.native_block_entity_sync(pos);
        game.destroy_block_progress(id, target, ((total * 10.0) as i32).clamp(0, 9));
    }
}

// The other deployer of a fist bump: the first one found at 2, 3 or 4 steps along `front`.
fn deployer_partner(game: &mut Game<'_>, pos: [i32; 3], front: [i32; 3]) -> Option<([i32; 3], i32)> {
    for i in 2..5 {
        let p = [pos[0] + front[0] * i, pos[1] + front[1] * i, pos[2] + front[2] * i];
        if game.native_block(p) == DEPLOYER {
            return Some((p, i));
        }
    }
    None
}

fn deployer_fist_start(game: &mut Game<'_>, pos: [i32; 3], front: [i32; 3], nbt: &mut Compound) -> bool {
    let Some((other, i)) = deployer_partner(game, pos, front) else { return false };
    let Some(on) = node_at(game, other) else { return false };
    if on.front != neg(front) {
        return false;
    }
    let ok = game
        .native_with_mod_block_entity(other, |e| get_int(&e.nbt, "dpunch", 0) == 1 && get_f32(&e.nbt, "speed") != 0.0)
        .unwrap_or(false);
    if !ok {
        return false;
    }
    let reach = (i - 2) as f32 * 0.5;
    let _ = game.native_with_mod_block_entity(other, move |e| {
        put_int(&mut e.nbt, "dfb", 1);
        put_f32(&mut e.nbt, "dre", reach);
        put_int(&mut e.nbt, "dt", 1000);
        put_int(&mut e.nbt, "dst", 1);
    });
    game.native_block_entity_sync(other);
    put_int(nbt, "dfb", 1);
    put_f32(nbt, "dre", reach);
    put_int(nbt, "dt", 1000);
    put_int(nbt, "dst", 1);
    true
}

fn deployer_fist_trigger(game: &mut Game<'_>, pos: [i32; 3], front: [i32; 3], nbt: &mut Compound) {
    let Some((other, _)) = deployer_partner(game, pos, front) else { return };
    let ready = game
        .native_with_mod_block_entity(other, |e| get_int(&e.nbt, "dfb", 0) == 1 && get_int(&e.nbt, "dst", 0) == 1 && get_int(&e.nbt, "dt", 0) <= 0)
        .unwrap_or(false);
    if !ready {
        return;
    }
    put_int(nbt, "dfb", 0);
    let _ = game.native_with_mod_block_entity(other, |e| {
        put_int(&mut e.nbt, "dfb", 0);
        put_int(&mut e.nbt, "dst", 2);
        put_int(&mut e.nbt, "dt", 1000);
    });
    game.native_block_entity_sync(other);
    let mid = [
        f64::from(pos[0] + other[0]) / 2.0 + 0.5,
        f64::from(pos[1] + other[1]) / 2.0 + 0.5,
        f64::from(pos[2] + other[2]) / 2.0 + 0.5,
    ];
    let _ = game.native_play_local_sound("minecraft:entity.player.attack.nodamage", mid, 0.75, 0.75, 0);
}

fn deployer_tick(game: &mut Game<'_>, pos: [i32; 3], nbt: &mut Compound, me: &Node, speed: f32) -> bool {
    if !server_side(game) {
        return false;
    }
    deployer_collect_loot(game, pos, nbt);
    if speed == 0.0 {
        return false;
    }
    let step = deployer_timer_speed(speed);
    let front = me.front;
    // a block that was being worn away and is gone ends its cracks
    if get_int(nbt, "dbx", i32::MIN) != i32::MIN {
        let b = [get_int(nbt, "dbx", 0), get_int(nbt, "dby", 0), get_int(nbt, "dbz", 0)];
        if is_air_name(&game.native_block(b)) {
            game.destroy_block_progress(drill_id(pos), b, -1);
            nbt.remove(&JavaString::from("dbx"));
            put_f32(nbt, "dbp", 0.0);
        }
    }
    let timer = get_int(nbt, "dt", 0);
    if timer > 0 {
        put_int(nbt, "dt", timer - step);
        return false;
    }
    let state = get_int(nbt, "dst", 0);
    let target = [pos[0] + front[0] * 2, pos[1] + front[1] * 2, pos[2] + front[2] * 2];
    if state == 1 {
        if get_int(nbt, "dfb", 0) == 1 {
            deployer_fist_trigger(game, pos, front, nbt);
        }
        deployer_activate(game, pos, front, nbt);
        let punch = get_int(nbt, "dpunch", 0) == 1;
        if !punch && front == [0, -1, 0] {
            if let Some((held, _)) = dep_held(nbt) {
                if let Some((i, rec)) = deploy_pick(game, target, &held) {
                    let sanding = ingredient_has(game, &serde_json::json!({ "tag": "create:sandpaper" }), &held);
                    deploy_apply(game, target, i, &rec);
                    dep_consume(game, pos, nbt, rec.keep);
                    // BeltDeployerCallbacks: a used up item breaks, then the pick up sound, then the sanding
                    if dep_held(nbt).is_none() {
                        sfx(game, "minecraft:entity.item.break", pos, 0.25, 1.0);
                    }
                    sfx(game, "minecraft:entity.item.pickup", pos, 0.25, 0.75);
                    if sanding {
                        sfx(game, "create:sanding_short", pos, 0.35, 1.0);
                    }
                }
            }
        }
        put_int(nbt, "dst", 2);
        put_int(nbt, "dt", 1000);
        return true;
    }
    if state == 2 {
        put_int(nbt, "dst", 0);
        put_int(nbt, "dt", 500);
        return true;
    }
    let dim = game.dim.id().to_string();
    let locked = game.native_neighbor_signal(&dim, pos) > 0;
    let mut changed = false;
    if (get_int(nbt, "dpow", 0) == 1) != locked {
        put_int(nbt, "dpow", if locked { 1 } else { 0 });
        changed = true;
    }
    // what the hand and its pockets hold
    let mut overflow = pair_list(nbt, "dov");
    if !overflow.is_empty() {
        put_int(nbt, "dt", step * 10);
        return changed;
    }
    let mut moved = false;
    let inv = pair_list(nbt, "dinv");
    let mut left_inv: Vec<(String, u32)> = Vec::new();
    for st in inv {
        if overflow.len() > 10 {
            left_inv.push(st);
        } else {
            overflow.push(st);
            moved = true;
        }
    }
    if let Some((h, c)) = dep_held(nbt) {
        if overflow.len() <= 10 && !dep_passes(nbt, &h) {
            overflow.push((h, c));
            dep_set(nbt, None, 0);
            moved = true;
        }
    }
    if moved {
        pair_store(nbt, "dinv", &left_inv);
        pair_store(nbt, "dov", &overflow);
        put_int(nbt, "dt", step * 10);
        return true;
    }
    let punch = get_int(nbt, "dpunch", 0) == 1;
    if !punch && !deployer_should_activate(game, nbt, front, target) {
        // with a belt or a depot below, it starts when something there waits for it
        let mut go = false;
        if front == [0, -1, 0] && !locked && deployer_belt_below(game, target) {
            if let Some((held, _)) = dep_held(nbt) {
                go = deploy_pick(game, target, &held).is_some();
            }
        }
        if !go {
            put_int(nbt, "dt", step * 10);
            return changed;
        }
    } else if punch && get_int(nbt, "dfb", 0) == 0 && deployer_fist_start(game, pos, front, nbt) {
        return true;
    }
    if locked {
        return changed;
    }
    put_f32(nbt, "dre", deployer_reach(game, pos, front));
    put_int(nbt, "dst", 1);
    put_int(nbt, "dt", 1000);
    true
}

// Where the crosshair ray enters the block at `pos`: the face it passes through and how deep the point is
// measured from the back of a block that points along `front`.
fn deployer_aim(game: &Game<'_>, pos: [i32; 3], front: [i32; 3]) -> Option<([i32; 3], f64)> {
    let (o, d) = game.aim()?;
    let lo = [f64::from(pos[0]), f64::from(pos[1]), f64::from(pos[2])];
    let mut t_in = 0.0f64;
    let mut face = [0; 3];
    for a in 0..3 {
        if d[a].abs() < 1e-9 {
            continue;
        }
        let (t0, t1) = ((lo[a] - o[a]) / d[a], (lo[a] + 1.0 - o[a]) / d[a]);
        let near = t0.min(t1);
        if near > t_in {
            t_in = near;
            face = [0; 3];
            face[a] = if d[a] > 0.0 { -1 } else { 1 };
        }
    }
    let axis = axis_of(front);
    let at = o[axis] + d[axis] * t_in - lo[axis];
    let depth = if front[axis] > 0 { at } else { 1.0 - at };
    Some((face, depth))
}

// Where the aim ray enters the deployer block, in block-local coordinates (0 to 1 on each axis).
fn deployer_hit(game: &Game<'_>, pos: [i32; 3]) -> Option<[f64; 3]> {
    let (o, d) = game.aim()?;
    let lo = [f64::from(pos[0]), f64::from(pos[1]), f64::from(pos[2])];
    let mut t_in = 0.0f64;
    for a in 0..3 {
        if d[a].abs() < 1e-9 {
            continue;
        }
        let (t0, t1) = ((lo[a] - o[a]) / d[a], (lo[a] + 1.0 - o[a]) / d[a]);
        t_in = t_in.max(t0.min(t1));
    }
    Some([o[0] + d[0] * t_in - lo[0], o[1] + d[1] * t_in - lo[1], o[2] + d[2] * t_in - lo[2]])
}

// A click on the deployer. The wrench on the front face flips between use and punch. An item on one of the two
// side faces sets the filter (the same item again clears it). With the hand near the front a click swaps the
// player stack with the held one.
fn deployer_click(game: &mut Game<'_>, pos: [i32; 3], held_item: Option<String>) -> bool {
    let Some(me) = node_at(game, pos) else { return false };
    let Some((face, depth)) = deployer_aim(game, pos, me.front) else { return false };
    if held_item.as_deref() == Some("create:wrench") {
        if face != me.front {
            return false;
        }
        let now = game.native_with_mod_block_entity(pos, |e| get_int(&e.nbt, "dpunch", 0)).unwrap_or(0);
        let next = if now == 1 { 0 } else { 1 };
        let _ = game.native_with_mod_block_entity(pos, move |e| put_int(&mut e.nbt, "dpunch", next));
        game.native_block_entity_sync(pos);
        say(game, if next == 1 { "Deployer: punch mode" } else { "Deployer: use mode" });
        return true;
    }
    let side = face != [0; 3] && axis_of(face) != axis_of(me.front) && axis_of(face) != me.chain_axis();
    // only the square of the filter slot (the middle of a side face) sets the filter; the rest of the block hands
    // the item to the hand, as in Create
    let on_slot = side
        && deployer_hit(game, pos)
            .map(|p| (0..3).filter(|a| *a != axis_of(face)).all(|a| (p[a] - 0.5).abs() <= 0.25))
            .unwrap_or(false);
    if on_slot {
        let Some(item) = held_item else { return false };
        let cleared = game
            .native_with_mod_block_entity(pos, move |e| {
                if dep_filter(&e.nbt) == item {
                    pair_store(&mut e.nbt, "dfi", &[]);
                    true
                } else {
                    pair_store(&mut e.nbt, "dfi", &[(item.clone(), 1)]);
                    false
                }
            })
            .unwrap_or(false);
        game.native_block_entity_sync(pos);
        say(game, if cleared { "Deployer: filter cleared" } else { "Deployer: filter set" });
        return true;
    }
    let _ = depth;
    let player = game.held().cloned();
    let inside = game.native_with_mod_block_entity(pos, |e| dep_held(&e.nbt).map(|h| (h, dep_dmg(&e.nbt)))).flatten();
    if player.is_none() && inside.is_none() {
        return false;
    }
    let put = player.map(|p| ((p.item.to_string(), p.count), p.damage));
    let _ = game.native_with_mod_block_entity(pos, move |e| match put {
        Some((h, d)) => dep_set(&mut e.nbt, Some(h), d),
        None => dep_set(&mut e.nbt, None, 0),
    });
    *game.held_mut() = inside.map(|((i, c), d)| dep_stack(&i, c, d));
    game.native_block_entity_sync(pos);
    true
}

// The deployer lets go of everything it carries when it is broken.
fn deployer_spill(game: &mut Game<'_>, pos: [i32; 3]) {
    spill_lists(game, pos, &["dh", "dinv", "dov"]);
}

static DEPLOYER_VIEW: Mutex<Vec<([i32; 3], i32, i32, f64)>> = Mutex::new(Vec::new());

// DeployerBlockEntity.getHandOffset: how far out the hand is. The timer that last arrived is run on by the time
// since, at the timer speed of the shaft.
fn deployer_offset(pos: [i32; 3], nbt: &Compound, speed: f64, now: f64, pose_len: f32, reach: f32) -> f32 {
    let state = get_int(nbt, "dst", 0);
    let timer = get_int(nbt, "dt", 0);
    let mut since = 0.0f64;
    if let Ok(mut g) = DEPLOYER_VIEW.lock() {
        match g.iter().position(|e| e.0 == pos) {
            Some(i) => {
                if g[i].1 == state && g[i].2 == timer {
                    since = now - g[i].3;
                } else {
                    g[i] = (pos, state, timer, now);
                }
            }
            None => g.push((pos, state, timer, now)),
        }
    }
    let run = (f64::from(timer) - since * f64::from(deployer_timer_speed(speed as f32))) as f32;
    let mut progress = 0.0f32;
    if state == 1 {
        progress = 1.0 - run / 1000.0;
    }
    if state == 2 {
        progress = run / 1000.0;
    }
    progress = progress.clamp(0.0, 1.0);
    if get_int(nbt, "dfb", 0) == 1 {
        progress *= progress;
    }
    (progress * (reach + pose_len)).min(21.0 / 16.0)
}

fn deployer_submit(game: &Game<'_>, pos: [i32; 3], state: BlockStateId, entity: &ModBlockEntity, draw: &mut BlockEntityDraw) {
    let Some(value) = game.native_block_state_property(state, "facing") else { return };
    let value = value.to_string();
    let Some(front) = parse_dir(&value) else { return };
    let first = game.native_block_state_property(state, "axis_along_first").map(|v| v == "true").unwrap_or(false);
    let mut node = Node::new(Kind::Deployer, axis_of(front), front);
    node.first = first;
    let speed = f64::from(get_f32(&entity.nbt, "speed"));
    through_shaft(game, pos, node.chain_axis(), speed, draw);
    // the crack on a block the deployer is breaking is the vanilla one (destroy_block_progress)
    // the filter sits on the two faces that are neither the hand's nor the shaft's
    let dflt = dep_filter(&entity.nbt);
    if !dflt.is_empty() {
        let side_axis = 3 - axis_of(front) - node.chain_axis();
        for sign in [-1, 1] {
            let mut face = [0i32; 3];
            face[side_axis] = sign;
            filter_item_draw(game, draw, &dflt, face, false, Some(0.5));
        }
    }
    let now = draw.game_time as f64 + f64::from(draw.partial);
    let reach = if get_f32(&entity.nbt, "dre") > 0.0 { get_f32(&entity.nbt, "dre") } else { 0.75 };
    let held = dep_held(&entity.nbt);
    let punch = get_int(&entity.nbt, "dpunch", 0) == 1;
    let (hand, pose_len) = if punch {
        ("create:deployer_hand_punching_part", 0.1875f32)
    } else if held.is_some() {
        ("create:deployer_hand_holding_part", 0.25)
    } else {
        ("create:deployer_hand_pointing_part", 0.0)
    };
    let offset = deployer_offset(pos, &entity.nbt, speed, now, pose_len, reach);
    let f = [front[0] as f32, front[1] as f32, front[2] as f32];
    draw.push();
    draw.translate([f[0] * offset, f[1] * offset, f[2] * offset]);
    // the pole is turned a quarter about its own axis on some placements
    draw.push();
    if first ^ (axis_of(front) == 2) {
        draw.rotate_about(f, 90.0, [0.5, 0.5, 0.5]);
    }
    game.native_draw_block(draw, "create:deployer_pole_part", &[("facing", value.as_str())]);
    draw.pop();
    game.native_draw_block(draw, hand, &[("facing", value.as_str())]);
    draw.pop();
    if let Some((item, count)) = held {
        let stack = dep_stack(&item, count, dep_dmg(&entity.nbt));
        let is_block = game.res.items().get(item.as_str()).map(|i| i.block.is_some()).unwrap_or(false) && !flat_item(game, &stack);
        let yaw = if front[1] != 0 {
            0.0f32
        } else {
            let a = match front {
                [0, 0, 1] => 0.0f32,
                [-1, 0, 0] => 90.0,
                [0, 0, -1] => 180.0,
                _ => 270.0,
            };
            if front[0] != 0 {
                -a
            } else {
                a
            }
        } + 180.0;
        let x_rot = if front[1] > 0 {
            90.0f32
        } else if front[1] < 0 {
            270.0
        } else {
            0.0
        };
        let display = front[1] > 0 && speed == 0.0 && !punch;
        draw.push();
        draw.translate([0.5 + f[0] * offset, 0.5 + f[1] * offset, 0.5 + f[2] * offset]);
        draw.rotate_about([0.0, 1.0, 0.0], yaw, [0.0, 0.0, 0.0]);
        if !display {
            draw.rotate_about([1.0, 0.0, 0.0], x_rot, [0.0, 0.0, 0.0]);
            draw.translate([0.0, 0.0, -0.6875]);
        }
        if punch {
            draw.translate([0.0, 0.125, -0.0625]);
        }
        let context;
        if display {
            let scale = if is_block { 1.25f32 } else { 1.0 };
            draw.translate([0.0, if is_block { 0.5625 } else { 0.6875 }, 0.0]);
            draw.scale([scale, scale, scale]);
            draw.rotate_about([0.0, 1.0, 0.0], ((draw.game_time as f64 + f64::from(draw.partial)) % 360.0) as f32, [0.0, 0.0, 0.0]);
            context = DisplayContext::Ground;
        } else {
            let scale = if is_block {
                0.75f32
            } else if punch {
                0.734375
            } else {
                0.5
            };
            draw.scale([scale, scale, scale]);
            context = if punch { DisplayContext::ThirdPersonRightHand } else { DisplayContext::Fixed };
        }
        game.native_draw_item(draw, &stack, context, None, pos[0] ^ pos[2]);
        draw.pop();
    }
    if speed == 0.0 {
        draw.keep();
    }
}

// The harvester stands where it is put: facing away from the block it is put on, or turned to the player when
// put on a floor or ceiling, and it follows a harvester behind it. It has no contraption to ride here.
fn harvester_placement(
    level: &GameLevel<'_>,
    state: BlockStateId,
    context: &PlacementContext,
    answer: &mut Option<Option<BlockStateId>>,
) {
    let normal = context.face.normal();
    let mut facing = if normal[1] != 0 { neg(nearest_looking(context.yaw, 0.0)) } else { normal };
    if normal[1] == 0 {
        let back = BlockPos::new(context.pos.x - normal[0], context.pos.y - normal[1], context.pos.z - normal[2]);
        let st = level.block_state(back);
        if level.facts.get(st).name.to_string() == "create:mechanical_harvester" {
            if let Some(f) = level.registry.state(st).and_then(|s| s.properties.get("facing")).and_then(|v| parse_dir(v)) {
                facing = f;
            }
        }
    }
    *answer = Some(level.native_state_with_property(state, "facing", dir_name(facing)));
}

// ---- hooks ----

pub fn block_entity(block: &str, entity: &mut Option<(String, Compound)>) {
    if entity.is_none() && block == DEPOT_BLOCK {
        *entity = Some((DEPOT_BE.to_string(), Compound::new()));
        return;
    }
    if entity.is_none() && is_fluid_block(block) {
        *entity = Some((FLUID_BE.to_string(), Compound::new()));
        return;
    }
    if entity.is_none() && block == BASIN_BLOCK {
        *entity = Some((BASIN_BE.to_string(), Compound::new()));
        return;
    }
    if entity.is_none() && funnel_brass(block).is_some() {
        *entity = Some((FUNNEL_BE.to_string(), Compound::new()));
        return;
    }
    if entity.is_none() && tunnel_name(block) {
        *entity = Some((TUNNEL_BE.to_string(), Compound::new()));
        return;
    }
    if entity.is_none() && block == BURNER_BLOCK {
        *entity = Some((BURNER_BE.to_string(), Compound::new()));
        return;
    }
    if entity.is_none() && block == ENGINE_BLOCK {
        *entity = Some((ENGINE_BE.to_string(), Compound::new()));
        return;
    }
    if entity.is_none() && is_chute_name(block) {
        *entity = Some((CHUTE_BE.to_string(), Compound::new()));
        return;
    }
    if entity.is_none() && kind_of(block).is_some() {
        let mut c = Compound::new();
        set_state(&mut c, 0.0, NONE_HOPS, None);
        *entity = Some((BE_ID.to_string(), c));
    }
}

pub fn ticks(block: &str, ticks: &mut bool) {
    if kind_of(block).is_some() || is_fluid_block(block) || block == BASIN_BLOCK || block == DEPOT_BLOCK || block == BURNER_BLOCK || block == ENGINE_BLOCK || is_chute_name(block) || funnel_brass(block).is_some() || tunnel_name(block) {
        *ticks = true;
    }
}

pub fn tick(game: &mut Game<'_>, pos: [i32; 3], entity: &mut ModBlockEntity) {
    if game.native_window() {
        client_fx(game, pos, &entity.nbt);
    } else if (game.ticks as i64 + i64::from(pos[0]) + i64::from(pos[2])).rem_euclid(8) == 0 && game.native_block(pos) == "create:belt" {
        // keeps the outline of every belt (placed now or in an old world) in step with its facing, part and slope
        belt_shape_fix(game, pos);
    } else if (game.ticks as i64 + i64::from(pos[0]) + i64::from(pos[2])).rem_euclid(8) == 3 && game.native_block(pos) == "create:mechanical_crafter" {
        crafter_look_fix(game, pos);
    }
    if entity.id == FLUID_BE {
        fluid_tick(game, pos, entity);
        return;
    }
    if entity.id == DEPOT_BE {
        if !game.native_window() {
            let before = depot_list(&entity.nbt);
            depot_bridge(entity);
            if depot_list(&entity.nbt) != before {
                game.native_block_entity_sync(pos);
            }
        }
        return;
    }
    if entity.id == BASIN_BE {
        if !game.native_window() {
            let before = (get_text(&entity.nbt, "in"), get_text(&entity.nbt, "out"));
            basin_bridge(entity);
            if before != (get_text(&entity.nbt, "in"), get_text(&entity.nbt, "out")) {
                game.native_block_entity_sync(pos);
            }
        }
        if basin_tick(game, pos, &mut entity.nbt) {
            game.native_block_entity_sync(pos);
        }
        return;
    }
    if entity.id == TUNNEL_BE {
        tunnel_tick(game, pos, &mut entity.nbt);
        entity.data.clear();
        entity.data.push(get_int(&entity.nbt, "mode", 0));
        return;
    }
    if entity.id == FUNNEL_BE {
        let committed = amount_commit(pos, &mut entity.nbt);
        if funnel_tick(game, pos, &mut entity.nbt) || committed {
            game.native_block_entity_sync(pos);
        }
        entity.data.clear();
        entity.data.push(get_int(&entity.nbt, "cnt", 16));
        return;
    }
    if entity.id == BURNER_BE {
        if burner_tick(game, pos, &mut entity.nbt) {
            game.native_block_entity_sync(pos);
        }
        return;
    }
    if entity.id == ENGINE_BE {
        if engine_tick(game, pos, &mut entity.nbt) {
            game.native_block_entity_sync(pos);
        }
        return;
    }
    if entity.id == CHUTE_BE {
        let committed = amount_commit(pos, &mut entity.nbt);
        if chute_tick(game, pos, &mut entity.nbt) || committed {
            game.native_block_entity_sync(pos);
        }
        entity.data.clear();
        entity.data.push(get_int(&entity.nbt, "cnt", 16));
        return;
    }
    if entity.id != BE_ID {
        return;
    }
    let Some(me) = node_at(game, pos) else { return };
    if me.kind == Kind::Support {
        support_tick(game, pos, entity);
        return;
    }
    if me.kind == Kind::Psi {
        psi_tick(game, pos, entity);
        return;
    }
    let old = get_f32(&entity.nbt, "speed");
    if me.kind == Kind::Powered {
        let now = game.ticks as i32;
        let until = get_int(&entity.nbt, "until", 0);
        if until == 0 {
            put_int(&mut entity.nbt, "until", now.wrapping_add(100));
        } else if now.wrapping_sub(until) > 100 {
            unpower(game, pos);
            return;
        }
    }
    if me.kind == Kind::LargeWheel {
        large_tick(game, pos, me.axis);
    }
    if me.kind == Kind::Motor {
        if let Ok(mut slot) = COMMIT.lock() {
            if let Some((key, value)) = *slot {
                if key == pos {
                    put_int(&mut entity.nbt, "rpm", value.clamp(-MOTOR_MAX_RPM, MOTOR_MAX_RPM));
                    *slot = None;
                }
            }
        }
    }
    let out = if me.kind.is_source() {
        let target = source_target(game, pos, &me, &entity.nbt);
        put_f32(&mut entity.nbt, "target", target);
        let mut load = get_int(&entity.nbt, "load", 0);
        let mut cap = get_int(&entity.nbt, "cap", 0);
        let mut over = get_int(&entity.nbt, "over", 0) == 1;
        if target == 0.0 {
            over = false;
            load = 0;
            cap = 0;
        } else {
            let now = game.ticks as i64;
            let due = (now + i64::from(pos[0]) * 3 + i64::from(pos[2])).rem_euclid(10) == 0;
            if due || cap == 0 {
                let (l, c) = analyse(game, pos, &me, target);
                load = l;
                cap = c;
                let now_over = l > c;
                if now_over && !over {
                    let line = sect()
                        + "cCreate: the network at "
                        + &pos[0].to_string()
                        + " "
                        + &pos[1].to_string()
                        + " "
                        + &pos[2].to_string()
                        + " is overstressed ("
                        + &l.to_string()
                        + " / "
                        + &c.to_string()
                        + " SU)";
                    game.native_chat(&line);
                }
                over = now_over;
            }
        }
        put_int(&mut entity.nbt, "over", if over { 1 } else { 0 });
        Out {
            speed: if over { 0.0 } else { target },
            hops: 0,
            parent: None,
            load,
            cap,
        }
    } else {
        step(game, pos, &me, &entity.nbt)
    };
    set_state(&mut entity.nbt, out.speed, out.hops, out.parent);
    put_int(&mut entity.nbt, "load", out.load);
    put_int(&mut entity.nbt, "cap", out.cap);
    if me.kind == Kind::Drill {
        drill_tick(game, pos, &mut entity.nbt, &me, out.speed);
    }
    if matches!(me.kind, Kind::Bearing | Kind::Windmill) {
        bearing_tick(game, pos, &mut entity.nbt, &me, old, out.speed);
    }
    if me.kind == Kind::Arm {
        arm_tick(game, pos, entity, out.speed);
    }
    if me.kind == Kind::Sequenced {
        if seq_tick(game, pos, &mut entity.nbt, out.speed) {
            game.native_block_entity_sync(pos);
        }
        entity.data.clear();
        entity.data.extend(seq_data(&entity.nbt));
    }
    if me.kind == Kind::Piston && piston_tick(game, pos, &mut entity.nbt, &me, out.speed) {
        game.native_block_entity_sync(pos);
    }
    if me.kind == Kind::Press && press_tick(game, pos, &mut entity.nbt, out.speed) {
        game.native_block_entity_sync(pos);
    }
    if me.kind == Kind::Mixer && mixer_tick(game, pos, &mut entity.nbt, out.speed) {
        game.native_block_entity_sync(pos);
    }
    if me.kind == Kind::Millstone && mill_tick(game, pos, &mut entity.nbt, out.speed) {
        game.native_block_entity_sync(pos);
    }
    if me.kind == Kind::Saw && saw_tick(game, pos, &mut entity.nbt, &me, out.speed) {
        game.native_block_entity_sync(pos);
    }
    if me.kind == Kind::Crusher && crush_tick(game, pos, &mut entity.nbt, &me, out.speed) {
        game.native_block_entity_sync(pos);
    }
    if me.kind == Kind::Crafter && crafter_tick(game, pos, &mut entity.nbt, out.speed) {
        game.native_block_entity_sync(pos);
    }
    if me.kind == Kind::Pump {
        pump_step(game, pos, &mut entity.nbt, &me, out.speed);
    }
    if me.kind == Kind::Hose {
        let moved = hose_tick(game, pos, &mut entity.nbt, out.speed);
        let was = get_int(&entity.nbt, "hm", 0) == 1;
        if moved {
            put_int(&mut entity.nbt, "hm", 1);
            game.native_block_entity_sync(pos);
        } else if was {
            // the hose stopped: it settles on a whole block, where the real rope and magnet blocks stand
            put_int(&mut entity.nbt, "hm", 0);
            let l = get_f32(&entity.nbt, "hl");
            let mut t = l.round().clamp(0.0, HOSE_MAX);
            if t > l && !hose_free(game, [pos[0], pos[1] - 1 - (t as i32), pos[2]]) {
                t = l.floor();
            }
            put_f32(&mut entity.nbt, "hl", t);
            game.native_block_entity_sync(pos);
        }
        if moved || was || (game.ticks as i64 + i64::from(pos[0]) + i64::from(pos[2])).rem_euclid(20) == 0 {
            let l = get_f32(&entity.nbt, "hl");
            hose_blocks(game, pos, l, moved);
        }
    }
    if me.kind == Kind::Valve {
        valve_tick(game, pos, &mut entity.nbt, out.speed);
    }
    if me.kind == Kind::Fan {
        fan_tick(game, pos, me.front, out.speed);
    }
    if me.kind == Kind::Deployer && deployer_tick(game, pos, &mut entity.nbt, &me, out.speed) {
        game.native_block_entity_sync(pos);
    }
    if me.kind == Kind::Belt {
        if belt_tick(game, pos, &mut entity.nbt, &me, out.speed) {
            game.native_block_entity_sync(pos);
        }
        if (game.ticks as i64 + i64::from(pos[0]) + i64::from(pos[2])).rem_euclid(5) == 0 {
            belt_validate(game, pos, &me);
        }
    }
    if matches!(me.kind, Kind::Clutch | Kind::Gearshift)
        && (game.ticks as i64 + i64::from(pos[0]) + i64::from(pos[2])).rem_euclid(2) == 0
    {
        redstone_sync(game, pos);
    }
    if me.is_chain() && (game.ticks as i64 + i64::from(pos[0]) + i64::from(pos[2])).rem_euclid(5) == 0 {
        chain_part(game, pos, &me);
    }
    if me.kind == Kind::Motor {
        let rpm = motor_rpm(&entity.nbt);
        entity.data.clear();
        entity.data.push(rpm);
        entity.data.push(out.load.min(32767));
        entity.data.push(out.cap.min(32767));
    }
    if out.speed.to_bits() != old.to_bits() {
        game.native_block_entity_sync(pos);
    }
}

pub fn update_tag(entity: &ModBlockEntity, tag: &mut Option<Compound>) {
    if entity.id == DEPOT_BE {
        let mut c = Compound::new();
        match depot_content(&entity.nbt) {
            Some(content) => depot_put(&mut c, Some(content)),
            None => {
                // an explicit empty, so a client that merges the tag drops the old item
                c.insert(JavaString::from("item"), Tag::String(JavaString::from("")));
                put_int(&mut c, "count", 0);
            }
        }
        let ex = get_text(&entity.nbt, "ex");
        c.insert(JavaString::from("ex"), Tag::String(JavaString::from(ex.as_str())));
        *tag = Some(c);
        return;
    }
    if entity.id == TUNNEL_BE {
        let mut c = Compound::new();
        for key in ["fa0", "fd0", "fa1", "fd1", "mode", "ctl"] {
            put_int(&mut c, key, get_int(&entity.nbt, key, 0));
        }
        for key in ["fl0", "fl1", "fl2", "fl3"] {
            let text = get_text(&entity.nbt, key);
            c.insert(JavaString::from(key), Tag::String(JavaString::from(text.as_str())));
        }
        *tag = Some(c);
        return;
    }
    if entity.id == FUNNEL_BE {
        let mut c = Compound::new();
        let flt = get_text(&entity.nbt, "flt");
        c.insert(JavaString::from("flt"), Tag::String(JavaString::from(flt.as_str())));
        put_int(&mut c, "cnt", get_int(&entity.nbt, "cnt", 16));
        // the flaps swing on the client by these two
        put_int(&mut c, "fa", get_int(&entity.nbt, "fa", 0));
        put_int(&mut c, "fd", get_int(&entity.nbt, "fd", 1));
        *tag = Some(c);
        return;
    }
    if entity.id == CHUTE_BE {
        let mut c = Compound::new();
        let fs = get_text(&entity.nbt, "fs");
        c.insert(JavaString::from("fs"), Tag::String(JavaString::from(fs.as_str())));
        let it = get_text(&entity.nbt, "it");
        c.insert(JavaString::from("it"), Tag::String(JavaString::from(it.as_str())));
        let flt = get_text(&entity.nbt, "flt");
        c.insert(JavaString::from("flt"), Tag::String(JavaString::from(flt.as_str())));
        for key in ["ic", "tm", "mv", "cnt"] {
            put_int(&mut c, key, get_int(&entity.nbt, key, 0));
        }
        *tag = Some(c);
        return;
    }
    if entity.id == ENGINE_BE {
        let mut c = Compound::new();
        put_f32(&mut c, "sp", get_f32(&entity.nbt, "sp"));
        put_f32(&mut c, "eff", get_f32(&entity.nbt, "eff"));
        *tag = Some(c);
        return;
    }
    if entity.id == BURNER_BE {
        let mut c = Compound::new();
        put_int(&mut c, "fuel", get_int(&entity.nbt, "fuel", 0));
        put_int(&mut c, "sup", get_int(&entity.nbt, "sup", 0));
        *tag = Some(c);
        return;
    }
    if entity.id == BASIN_BE {
        let mut c = Compound::new();
        for key in ["in", "out"] {
            let text = get_text(&entity.nbt, key);
            c.insert(JavaString::from(key), Tag::String(JavaString::from(text.as_str())));
        }
        put_int(&mut c, "mix", get_int(&entity.nbt, "mix", 0));
        let fl = get_text(&entity.nbt, "fl");
        c.insert(JavaString::from("fl"), Tag::String(JavaString::from(fl.as_str())));
        put_int(&mut c, "fa", get_int(&entity.nbt, "fa", 0));
        *tag = Some(c);
        return;
    }
    if entity.id == FLUID_BE {
        let mut c = Compound::new();
        let fl = get_text(&entity.nbt, "fl");
        c.insert(JavaString::from("fl"), Tag::String(JavaString::from(fl.as_str())));
        put_int(&mut c, "fa", get_int(&entity.nbt, "fa", 0));
        let ff = get_text(&entity.nbt, "ff");
        c.insert(JavaString::from("ff"), Tag::String(JavaString::from(ff.as_str())));
        put_int(&mut c, "fd", get_int(&entity.nbt, "fd", 0));
        put_int(&mut c, "sw", get_int(&entity.nbt, "sw", 0));
        // the spout's filling: when it began and what it pours (the stream is drawn from these)
        put_int(&mut c, "st", get_int(&entity.nbt, "st", 0));
        put_int(&mut c, "sd", get_int(&entity.nbt, "sd", 0));
        put_text(&mut c, "sf", &get_text(&entity.nbt, "sf"));
        let hi = get_text(&entity.nbt, "hi");
        c.insert(JavaString::from("hi"), Tag::String(JavaString::from(hi.as_str())));
        put_int(&mut c, "ht", get_int(&entity.nbt, "ht", 0));
        let att = get_text(&entity.nbt, "as");
        c.insert(JavaString::from("as"), Tag::String(JavaString::from(att.as_str())));
        *tag = Some(c);
        return;
    }
    if entity.id == BE_ID {
        let mut c = Compound::new();
        put_f32(&mut c, "speed", get_f32(&entity.nbt, "speed"));
        put_f32(&mut c, "sqm", get_f32(&entity.nbt, "sqm"));
        // the way to the block feeding this one: a gearbox draws each of its shaft halves by it
        if let Some(p) = get_parent(&entity.nbt) {
            c.insert(JavaString::from("parent"), Tag::IntArray(p.to_vec()));
        }
        // a piston draws its gliding head from these
        put_int(&mut c, "pext", get_int(&entity.nbt, "pext", 0));
        put_f32(&mut c, "ppg", get_f32(&entity.nbt, "ppg"));
        put_int(&mut c, "psm", get_int(&entity.nbt, "psm", 0));
        put_int(&mut c, "pmv", get_int(&entity.nbt, "pmv", 0));
        put_int(&mut c, "prr", get_int(&entity.nbt, "prr", 0));
        if piston_has_pc(&entity.nbt) {
            put_text(&mut c, "pcb", &get_text(&entity.nbt, "pcb"));
            put_int(&mut c, "pcd", get_int(&entity.nbt, "pcd", 0));
        }
        put_f32(&mut c, "pp", get_f32(&entity.nbt, "pp"));
        put_f32(&mut c, "mp", get_f32(&entity.nbt, "mp"));
        put_f32(&mut c, "hl", get_f32(&entity.nbt, "hl"));
        let bi = get_text(&entity.nbt, "bi");
        c.insert(JavaString::from("bi"), Tag::String(JavaString::from(bi.as_str())));
        put_int(&mut c, "sp", get_int(&entity.nbt, "sp", 0));
        for key in ["cp", "cr", "ch", "cs", "bp", "bx", "by", "bz"] {
            put_int(&mut c, key, get_int(&entity.nbt, key, 0));
        }
        for key in ["mi", "cq", "bc", "bv"] {
            let text = get_text(&entity.nbt, key);
            c.insert(JavaString::from(key), Tag::String(JavaString::from(text.as_str())));
        }
        for key in ["ci", "si", "co", "mq"] {
            let text = get_text(&entity.nbt, key);
            c.insert(JavaString::from(key), Tag::String(JavaString::from(text.as_str())));
        }
        if get_int(&entity.nbt, "exq", -1) >= 0 {
            // a portable storage interface: how far it is out, over what gap, whether powered and connected
            for key in ["exq", "dstq", "pw", "con"] {
                put_int(&mut c, key, get_int(&entity.nbt, key, 0));
            }
        }
        let psx = get_text(&entity.nbt, "psx");
        if !psx.is_empty() || get_int(&entity.nbt, "run", -1) >= 0 {
            put_text(&mut c, "psx", &psx);
        }
        if get_int(&entity.nbt, "run", -1) >= 0 {
            // a bearing: what it carries, whether it runs, the angle it has and its sail count
            let cb = get_text(&entity.nbt, "cb");
            put_text(&mut c, "cb", &cb);
            put_int(&mut c, "run", get_int(&entity.nbt, "run", 0));
            put_int(&mut c, "sails", get_int(&entity.nbt, "sails", 0));
            put_f32(&mut c, "ang", get_f32(&entity.nbt, "ang"));
            put_int(&mut c, "stl", get_int(&entity.nbt, "stl", 0));
            put_text(&mut c, "crk", &get_text(&entity.nbt, "crk"));
        }
        if get_int(&entity.nbt, "ainit", -1) >= 0 {
            // a mechanical arm: its points, where it is going and has been, how far, and what it is doing
            put_text(&mut c, "pts", &get_text(&entity.nbt, "pts"));
            for key in ["cpi", "ppi", "ph"] {
                put_int(&mut c, key, get_int(&entity.nbt, key, -1));
            }
            put_f32(&mut c, "cpp", get_f32(&entity.nbt, "cpp"));
            put_int(&mut c, "ainit", 1);
            // what the claw holds (the client copy has no item slots)
            put_text(&mut c, "hi", &get_text(&entity.nbt, "hi"));
            put_int(&mut c, "hc", get_int(&entity.nbt, "hc", 0));
        }
        *tag = Some(c);
    }
}

// Clicks. Each use reaches this hook once per hand, so the depot, belt and connector ignore a repeat of
// the same click. The creative motor is left to the game, which opens its screen the normal way.
static LAST_CLICK: Mutex<Option<(i64, [i32; 3])>> = Mutex::new(None);

fn fresh_click(game: &Game<'_>, pos: [i32; 3]) -> bool {
    let now = game.ticks as i64;
    match LAST_CLICK.lock() {
        Ok(mut last) => {
            if let Some((t, p)) = *last {
                if p == pos && now - t <= 3 {
                    return false;
                }
            }
            *last = Some((now, pos));
            true
        }
        Err(_) => true,
    }
}

fn stack_of(item: &str, count: u32) -> ItemStack {
    ItemStack { item: Arc::from(item), count, damage: 0, extra: None }
}

// Where taken items appear: at the player eyes, so they are picked up at once.
fn at_player(game: &Game<'_>, pos: [i32; 3]) -> [f64; 3] {
    match game.eye_position() {
        Some(p) => p,
        None => [f64::from(pos[0]) + 0.5, f64::from(pos[1]) + 1.0, f64::from(pos[2]) + 0.5],
    }
}

// Which of the n stacks on the depot the crosshair is nearest to: the view ray is cut with the depot box
// and the stack whose place is closest to where it enters is the one.
fn depot_aim_slot(game: &Game<'_>, pos: [i32; 3], n: usize) -> usize {
    let Some((o, d)) = game.aim() else { return 0 };
    let lo = [f64::from(pos[0]), f64::from(pos[1]), f64::from(pos[2])];
    let hi = [lo[0] + 1.0, lo[1] + 0.8125, lo[2] + 1.0];
    let mut t_in = 0.0f64;
    for a in 0..3 {
        if d[a].abs() < 1e-9 {
            continue;
        }
        let (t0, t1) = ((lo[a] - o[a]) / d[a], (hi[a] - o[a]) / d[a]);
        t_in = t_in.max(t0.min(t1));
    }
    let hx = o[0] + d[0] * t_in - lo[0];
    let hz = o[2] + d[2] * t_in - lo[2];
    let mut best = 0usize;
    let mut best_d = f64::MAX;
    for k in 0..n.min(DEPOT_SLOTS) {
        let [dx, dz] = depot_spot(n.min(DEPOT_SLOTS), k);
        let dist = (hx - (0.5 + f64::from(dx))).powi(2) + (hz - (0.5 + f64::from(dz))).powi(2);
        if dist < best_d {
            best_d = dist;
            best = k;
        }
    }
    best
}

// A click on the depot. By hand it has one slot: a held stack goes on only when the depot is empty (or
// tops up the same item); the others, results and by-products, come from the press, a basin or a funnel.
// An empty hand takes the whole stack the crosshair is on.
fn depot_click(game: &mut Game<'_>, pos: [i32; 3]) {
    if depot_at(game, pos).is_none() {
        return;
    }
    let held = game.held().cloned();
    if let Some(h) = held {
        if h.count > 0 {
            let item = h.item.to_string();
            let count = h.count;
            let added = game
                .native_with_mod_block_entity(pos, move |e| {
                    let mut list = depot_list(&e.nbt);
                    let slots = if list.is_empty() { 1 } else { list.len() };
                    let n = stacks_add(&mut list, &item, count, slots);
                    if n > 0 {
                        depot_store(&mut e.nbt, &list);
                    }
                    n
                })
                .unwrap_or(0);
            if added > 0 {
                sfx(game, "minecraft:entity.item.frame.add_item", pos, 0.6, 1.0);
                game.native_block_entity_sync(pos);
                if added >= count {
                    *game.held_mut() = None;
                } else {
                    let mut rest = h.clone();
                    rest.count = count - added;
                    *game.held_mut() = Some(rest);
                }
            }
            return;
        }
    }
    let have = game.native_with_mod_block_entity(pos, |e| depot_list(&e.nbt).len()).unwrap_or(0);
    if have == 0 {
        return;
    }
    let idx = depot_aim_slot(game, pos, have);
    let taken = game
        .native_with_mod_block_entity(pos, move |e| {
            let mut list = depot_list(&e.nbt);
            if idx >= list.len() {
                return None;
            }
            let st = list.remove(idx);
            depot_store(&mut e.nbt, &list);
            Some(st)
        })
        .flatten();
    if let Some((item, count)) = taken {
        sfx(game, "minecraft:entity.item.frame.remove_item", pos, 0.6, 1.0);
        game.native_block_entity_sync(pos);
        let at = at_player(game, pos);
        game.spawn_item(stack_of(&item, count), at, [0.0, 0.0, 0.0], 0);
    }
}

// An empty hand takes one item off the belt piece, the one nearest the middle.
fn belt_take(game: &mut Game<'_>, pos: [i32; 3]) -> bool {
    let taken = game
        .native_with_mod_block_entity(pos, |e| {
            let mut v = belt_items(&e.nbt);
            if v.is_empty() {
                return None;
            }
            let mut best = 0;
            for i in 0..v.len() {
                if (v[i].p - 0.5).abs() < (v[best].p - 0.5).abs() {
                    best = i;
                }
            }
            let item = v[best].item.clone();
            if v[best].count > 1 {
                v[best].count -= 1;
            } else {
                v.remove(best);
            }
            belt_store(&mut e.nbt, &v);
            Some(item)
        })
        .flatten();
    let Some(item) = taken else { return false };
    game.native_block_entity_sync(pos);
    let at = at_player(game, pos);
    game.spawn_item(stack_of(&item, 1), at, [0.0, 0.0, 0.0], 0);
    true
}

// The depot is broken: what lies on it drops. A belt piece is broken: the whole belt comes apart.
pub fn destroyed(game: &mut Game<'_>, pos: [i32; 3], state: BlockStateId) {
    let name = game.res.facts().get(state).name.to_string();
    if name == DEPOT_BLOCK {
        let all = game.native_with_mod_block_entity(pos, |e| depot_list(&e.nbt)).unwrap_or_default();
        let at = [f64::from(pos[0]) + 0.5, f64::from(pos[1]) + 0.5, f64::from(pos[2]) + 0.5];
        for (item, count) in all {
            game.spawn_item(stack_of(&item, count), at, [0.0, 0.1, 0.0], 10);
        }
    } else if is_chute_name(&name) {
        let held = game.native_with_mod_block_entity(pos, |e| chute_item(&e.nbt)).flatten();
        if let Some((item, count)) = held {
            let at = [f64::from(pos[0]) + 0.5, f64::from(pos[1]) + 0.5, f64::from(pos[2]) + 0.5];
            game.spawn_item(stack_of(&item, count), at, [0.0, 0.1, 0.0], 10);
        }
    } else if name == "create:millstone" {
        spill_lists(game, pos, &["mi", "mo"]);
    } else if name == DEPLOYER {
        deployer_spill(game, pos);
    } else if name == "create:mechanical_crafter" {
        spill_lists(game, pos, &["ci", "co"]);
    } else if name == BASIN_BLOCK {
        basin_spill(game, pos);
    } else if name == "create:belt" {
        belt_spill(game, pos);
        belt_dismantle(game, pos, Some(pos));
    } else if name == HOSE {
        let dim = game.dim.id().to_string();
        for k in 1..=(HOSE_MAX as i32 + 2) {
            let cell = [pos[0], pos[1] - k, pos[2]];
            let here = game.native_block(cell).to_string();
            if here == ROPE || here == MAGNET {
                game.native_set_block(&dim, cell, BlockStateId(0), 3);
            }
        }
    } else if name == "create:mechanical_bearing" || name == "create:windmill_bearing" {
        bearing_release(game, pos);
    } else if name == LARGE_WHEEL {
        let axis = game.native_block_state_property(state, "facing").and_then(|v| parse_dir(&v.to_string())).map(axis_of);
        if let Some(a) = axis {
            large_clear(game, pos, a);
        }
    } else if name == WHEEL_STRUCT {
        large_struct_broken(game, pos);
    } else if name == ENGINE_BLOCK {
        engine_removed(game, pos, state);
    } else if name == PISTON_HEAD || name == PISTON_POLE {
        piston_part_broken(game, pos, state);
    } else if matches!(kind_of(&name), Some(Kind::Piston)) {
        piston_removed(game, pos, state);
    }
}

// A click on the depot puts the held stack on it or takes it off; on a belt it puts the held stack on the
// belt; on the hand crank it turns the crank (hold the use button to keep it turning); on any other kinetic
// block it tells the player its speed and the network stress.
pub fn right_click(game: &mut Game<'_>, pos: [i32; 3], canceled: &mut bool) {
    let held_item = game.held().map(|h| h.item.to_string());
    // the arm: with its item in the hand a click picks the blocks it will work on; an empty hand switches its mode
    {
        let nm = game.native_block(pos);
        if held_item.as_deref() == Some(ARM_BLOCK) {
            if nm == ARM_BLOCK {
                if fresh_click(game, pos) {
                    arm_click(game, pos, true);
                }
                *canceled = true;
                return;
            }
            if arm_point_kind(game, pos).is_some() {
                if fresh_click(game, pos) {
                    arm_select(game, pos);
                }
                *canceled = true;
                return;
            }
        }
        if nm == ARM_BLOCK && held_item.is_none() {
            if fresh_click(game, pos) {
                arm_click(game, pos, false);
            }
            *canceled = true;
            return;
        }
    }
    if game.native_block(pos) == "create:belt" {
        // dye colours the whole belt, a casing covers one piece, a wrench takes the cover off
        let done = match held_item.as_deref() {
            Some(item) if dye_color(item).is_some() => {
                if fresh_click(game, pos) {
                    if let Some(c) = dye_color(item) {
                        if belt_dye(game, pos, c) {
                            take_held(game, 1);
                        }
                    }
                }
                true
            }
            Some(item) if item == "create:andesite_casing" || item == "create:brass_casing" => {
                if fresh_click(game, pos) && belt_cover_click(game, pos, item) {
                    take_held(game, 1);
                }
                true
            }
            Some("create:wrench") => {
                let had = !belt_cover_of(game, pos).is_empty();
                if had && fresh_click(game, pos) {
                    belt_uncover(game, pos);
                }
                had
            }
            _ => false,
        };
        if done {
            *canceled = true;
            return;
        }
    }
    if held_item.as_deref() == Some("create:belt_connector") {
        if fresh_click(game, pos) {
            belt_connector(game, pos);
        }
        *canceled = true;
        return;
    }
    if held_item.as_deref() == Some(GLUE_ITEM) {
        if fresh_click(game, pos) {
            glue_click(game, pos);
        }
        *canceled = true;
        return;
    }
    let name = game.native_block(pos);
    if held_item.as_deref() == Some("create:wrench") && name == ENGINE_BLOCK {
        // the engine's rotation direction option (Create scrolls it on the engine; here the wrench flips it)
        if fresh_click(game, pos) {
            let flipped = game.native_with_mod_block_entity(pos, |e| {
                let r = 1 - get_int(&e.nbt, "rev", 0);
                put_int(&mut e.nbt, "rev", r);
                r
            });
            let text = if flipped == Some(1) { "counter-clockwise" } else { "clockwise" };
            say(game, &("Create: steam engine turns ".to_string() + text));
        }
        *canceled = true;
        return;
    }
    if held_item.as_deref() == Some("create:wrench") && name.starts_with("create:") {
        let crafter = name == "create:mechanical_crafter";
        if sneaking(game) || !crafter {
            if fresh_click(game, pos) {
                let sn = sneaking(game);
                // a funnel turns between pulling in and taking out, a deployer between use and punch, a
                // chute loses its casing: those clicks are theirs; the rest of the wrench turns the block
                let mut handled = false;
                if !sn {
                    if let Some(brass) = funnel_brass(&name) {
                        funnel_click(game, pos, brass, Some("create:wrench"));
                        handled = true;
                    } else if tunnel_name(&name) {
                        tunnel_click(game, pos, Some("create:wrench"), false);
                        handled = true;
                    } else if name == DEPLOYER {
                        handled = deployer_click(game, pos, held_item.clone());
                    } else if is_chute_name(&name) {
                        handled = chute_click(game, pos, name == SMART_CHUTE, held_item.as_deref());
                    }
                }
                if !handled {
                    let done = if sn { wrench_dismantle(game, pos) } else { wrench_rotate(game, pos, &name) };
                    if done {
                        sfx(game, if sn { "minecraft:block.anvil.place" } else { "minecraft:block.copper.hit" }, pos, 0.5, 1.2);
                    }
                }
            }
            *canceled = true;
            return;
        }
    }
    if name == MOTOR_BLOCK {
        if let Ok(mut at) = MOTOR_AT.lock() {
            *at = Some(pos);
        }
        return;
    }
    if (name == "create:mechanical_bearing" || name == "create:windmill_bearing") && held_item.is_none() {
        if fresh_click(game, pos) {
            bearing_toggle(game, pos);
        }
        *canceled = true;
        return;
    }
    if name == TANK || name == SPOUT || name == DRAIN {
        let bucket = held_item.as_deref().map(|h| h == "minecraft:bucket" || bucket_fluid(h).is_some()).unwrap_or(false);
        if bucket {
            // Every click event of a tap is cancelled, so the bucket never places water beside the block.
            *canceled = true;
        }
        if fresh_click(game, pos) {
            if bucket_click(game, pos) {
                *canceled = true;
                return;
            }
            if !bucket {
                fluid_info(game, pos, &name);
            }
        }
        return;
    }
    if name == "create:millstone" || name == "create:mechanical_crafter" {
        if fresh_click(game, pos) {
            let done = if name == "create:millstone" {
                millstone_click(game, pos)
            } else {
                crafter_click(game, pos, held_item.clone())
            };
            if done {
                *canceled = true;
                return;
            }
        } else {
            *canceled = true;
            return;
        }
    }
    if name == DEPOT_BLOCK {
        if fresh_click(game, pos) {
            depot_click(game, pos);
        }
        *canceled = true;
        return;
    }
    if name == BASIN_BLOCK {
        // as in Create, the basin takes nothing from the hand (items are dropped in); an empty hand takes out
        if held_item.is_some() {
            // buckets fill and empty the basin like a tank
            if fresh_click(game, pos) && bucket_click(game, pos) {
                *canceled = true;
            }
            return;
        }
        if fresh_click(game, pos) {
            basin_click(game, pos);
        }
        *canceled = true;
        return;
    }
    if name == "create:brass_tunnel" {
        // the slots answer, nothing else: the side slots take a filter, the box on top and the side slots open the
        // mode menu with an empty hand
        let Some(slot) = filter_slot_aimed(game, pos, &name) else {
            // off the boxes the tunnel is a plain block: crouching with a block in hand places it; any other click
            // does nothing (it would open the settings menu)
            if !(held_item.is_some() && crouching(game)) {
                *canceled = true;
            }
            // an empty hand on the body says how the row looks to the game (see the chat)
            if held_item.is_none() && !crouching(game) && fresh_click(game, pos) {
                tunnel_info(game, pos);
            }
            return;
        };
        if crouching(game) {
            if fresh_click(game, pos) {
                if slot.top {
                    tunnel_step_mode(game, pos, 1);
                } else {
                    tunnel_click(game, pos, None, true);
                }
            }
            *canceled = true;
            return;
        }
        if held_item.is_some() {
            if !slot.top && fresh_click(game, pos) {
                tunnel_click(game, pos, held_item.as_deref(), false);
            }
            *canceled = true;
            return;
        }
        // an empty hand opens the mode menu only from the box on top; the filter boxes on the sides have no menu
        // (they say how the row of tunnels looks to the game instead)
        if !slot.top {
            *canceled = true;
            if fresh_click(game, pos) {
                tunnel_info(game, pos);
            }
        }
        return;
    }
    if let Some(brass) = funnel_brass(&name) {
        // only the filter box of a brass funnel takes clicks: an item sets the filter, an empty hand opens the
        // amount menu and a crouching click removes the filter. Anywhere else the click is the block's own.
        if !brass {
            return;
        }
        // as in Create the slot is the only place that answers: aim at it to set the filter or open the menu
        if !filter_box_hit(game, pos, &name) {
            // off the box it is a plain block: crouching with a block in hand places it, any other click does nothing
            if !(held_item.is_some() && crouching(game)) {
                *canceled = true;
            }
            return;
        }
        if crouching(game) {
            if fresh_click(game, pos) {
                filter_clear(game, pos, "Brass funnel");
            }
            *canceled = true;
            return;
        }
        if held_item.is_none() {
            return;
        }
        if fresh_click(game, pos) {
            funnel_click(game, pos, brass, held_item.as_deref());
        }
        *canceled = true;
        return;
    }
    if name == EMPTY_BURNER {
        if fresh_click(game, pos) {
            if burner_fill(game, pos) {
                *canceled = true;
                return;
            }
        } else {
            *canceled = true;
            return;
        }
    }
    if name == BURNER_BLOCK && held_item.is_some() {
        if fresh_click(game, pos) && burner_click(game, pos) {
            *canceled = true;
            return;
        }
    }
    if is_chute_name(&name) {
        let smart = name == SMART_CHUTE;
        if smart {
            // the filter box sits on the sides: an item sets it, an empty hand opens the amount menu and a
            // crouching click removes the filter
            if !filter_box_hit(game, pos, &name) {
                if held_item.is_none() {
                    *canceled = true;
                }
                return;
            }
            if crouching(game) {
                if fresh_click(game, pos) {
                    filter_clear(game, pos, "Smart chute");
                }
                *canceled = true;
                return;
            }
            if held_item.is_none() {
                return;
            }
            if fresh_click(game, pos) {
                chute_click(game, pos, true, held_item.as_deref());
            }
            *canceled = true;
            return;
        }
        if fresh_click(game, pos) && chute_click(game, pos, smart, held_item.as_deref()) {
            *canceled = true;
        }
        return;
    }
    if name == "create:belt" && held_item.as_deref() == Some("create:shaft") {
        if fresh_click(game, pos) {
            belt_add_pulley(game, pos);
        }
        *canceled = true;
        return;
    }
    // as in Create, a belt takes no item from the hand (only a package, which this pack has none of): items
    // come onto it by being dropped on it, and a block in the hand is placed against it as usual
    if name == "create:belt" && held_item.is_none() {
        if fresh_click(game, pos) && belt_take(game, pos) {
            *canceled = true;
            return;
        }
    }
    if name == DEPLOYER && fresh_click(game, pos) && deployer_click(game, pos, held_item.clone()) {
        *canceled = true;
        return;
    }
    if name == ENGINE_BLOCK && fresh_click(game, pos) {
        engine_info(game, pos);
        return;
    }
    let Some(me) = node_at(game, pos) else { return };
    if me.kind == Kind::Pump && held_item.is_none() && fresh_click(game, pos) {
        pump_info(game, pos, &me);
    }
    if me.kind == Kind::Piston && held_item.is_none() && fresh_click(game, pos) {
        piston_info(game, pos, &me);
    }
    if me.kind == Kind::Handle {
        let now = game.ticks as i32;
        let until = now.wrapping_add(CRANK_TICKS);
        let _ = game.native_with_mod_block_entity(pos, move |e| {
            let last = get_int(&e.nbt, "until", now.wrapping_sub(100));
            if now.wrapping_sub(last) > 10 {
                let d = get_int(&e.nbt, "hdir", 1);
                put_int(&mut e.nbt, "hdir", -d);
            }
            put_int(&mut e.nbt, "until", until);
        });
        sfx(game, "create:cranking", pos, 0.5, 1.0);
    }
    if me.kind == Kind::Crank {
        let until = (game.ticks as i32).wrapping_add(CRANK_TICKS);
        let _ = game.native_with_mod_block_entity(pos, |e| {
            put_int(&mut e.nbt, "until", until);
        });
        sfx(game, "create:cranking", pos, 0.5, 1.0);
    }
    let info = game.native_with_mod_block_entity(pos, |e| {
        (get_f32(&e.nbt, "speed"), get_int(&e.nbt, "load", 0), get_int(&e.nbt, "cap", 0))
    });
    if let Some((speed, load, cap)) = info {
        let s = sect();
        let line = s.clone()
            + "7"
            + me.kind.label()
            + ": "
            + &s
            + "f"
            + &(speed.round() as i32).to_string()
            + " RPM "
            + &s
            + "7| stress "
            + &s
            + "f"
            + &load.to_string()
            + &s
            + "7 / "
            + &s
            + "f"
            + &cap.to_string()
            + " SU";
        game.native_chat(&line);
    }
    if me.kind == Kind::Crusher {
        crusher_info(game, pos);
    }
    if me.kind == Kind::Pump {
        let held = game.native_with_mod_block_entity(pos, |e| (get_text(&e.nbt, "fl"), get_int(&e.nbt, "fa", 0)));
        if let Some((fl, amt)) = held {
            let s = sect();
            let what = if amt > 0 { fluid_title(&fl) } else { "empty" };
            let line = s.clone() + "7Pump holds: " + &s + "f" + what + " " + &amt.to_string() + &s + "7 mB";
            game.native_chat(&line);
        }
    }
    if me.kind == Kind::Hose {
        let l = game.native_with_mod_block_entity(pos, |e| get_f32(&e.nbt, "hl")).unwrap_or(0.0);
        let s = sect();
        let line = s.clone() + "7Hose length: " + &s + "f" + &((l * 10.0).round() / 10.0).to_string() + &s + "7 blocks (turn one way to lower, the other to raise)";
        game.native_chat(&line);
    }
    if me.kind == Kind::Valve {
        let open = game.native_block_property(pos, "enabled").map(|v| v == "true").unwrap_or(false);
        let s = sect();
        let line = s.clone() + "7Fluid Valve: " + &s + "f" + if open { "open" } else { "closed" } + &s + "7 (turn it one way to open, the other to close)";
        game.native_chat(&line);
    }
}

// The block entity draws the moving part (`<block>_part`, never placed); the placed blocks
// own model is empty for shafts and cogs (the others keep their casing and only the moving
// part is drawn). A turning part is drawn about the blocks centre, with Creates own phase
// offset: it depends only on the coordinates across the axis, so blocks along one shaft line
// stay aligned and meshing neighbours sit half a tooth apart. The press head moves up and
// down instead.
pub fn submit(
    game: &Game<'_>,
    pos: [i32; 3],
    block: &str,
    state: BlockStateId,
    entity: &ModBlockEntity,
    draw: &mut BlockEntityDraw,
) {
    if block == ARM_BLOCK {
        arm_submit(game, pos, state, entity, draw);
        return;
    }
    if block == SMART_CHUTE || block == "create:brass_funnel" || block == "create:brass_tunnel" {
        slot_frame_submit(game, pos, block, draw);
    }
    if block == "create:creative_motor" {
        draw.light = open_light(game, pos);
    }
    if block == BASIN_BLOCK {
        basin_submit(game, pos, entity, draw);
        return;
    }
    if block == BURNER_BLOCK {
        burner_submit(game, entity, draw);
        return;
    }
    if block == ENGINE_BLOCK {
        engine_submit(game, pos, state, entity, draw);
        return;
    }
    if block == LARGE_WHEEL {
        large_wheel_submit(game, pos, state, entity, draw);
        return;
    }
    if is_chute_name(block) {
        chute_submit(game, state, entity, draw);
        return;
    }
    if tunnel_name(block) {
        tunnel_flaps_submit(game, pos, state, entity, draw);
        return;
    }
    if funnel_brass(block).is_some() {
        funnel_flaps_submit(game, pos, state, entity, draw);
    }
    if block == "create:brass_funnel" {
        let face = game.native_block_state_property(state, "facing").and_then(|v| parse_dir(&v.to_string())).unwrap_or([0, 1, 0]);
        let on_belt = game.native_block_state_property(state, "on_belt").map(|v| v.to_string() == "true").unwrap_or(false);
        let inline = game.native_block_state_property(state, "inline").map(|v| v.to_string() == "true").unwrap_or(false);
        let flt = get_text(&entity.nbt, "flt");
        for (n, out, y, tilt) in funnel_slot_spec(face, on_belt, inline) {
            // drawn a hair in front of the slot plane so it does not sink into the model
            let out = if face[1] != 0 { out + 0.005 } else { out };
            filter_item_draw_tilt(game, draw, &flt, n, false, Some(y), Some(out), tilt);
        }
        return;
    }
    if block == "create:mechanical_mixer" {
        mixer_submit(game, pos, state, entity, draw);
        return;
    }
    if block == DEPOT_BLOCK {
        let list = depot_list(&entity.nbt);
        let n = list.len().min(DEPOT_SLOTS);
        for (k, (item, count)) in list.iter().take(n).enumerate() {
            let stack = ItemStack { item: Arc::from(item.as_str()), count: *count, damage: 0, extra: None };
            let [dx, dz] = depot_spot(n, k);
            let flat = flat_item(game, &stack);
            // a flat item lies on the depot as in Create; a solid item sits on its top (13 of 16)
            let top = if flat {
                0.84
            } else {
                let (lo, _) = game.resolve_item(&stack, DisplayContext::Ground, None, 0).bounding_box();
                0.8125 - lo.y + 0.005
            };
            for c in 0..stack_copies(*count) {
                let o = copy_offset(c, !flat);
                draw.push();
                draw.translate([0.5 + dx + o[0], top + o[1], 0.5 + dz + o[2]]);
                if flat {
                    draw.rotate_about([1.0, 0.0, 0.0], 90.0, [0.0, 0.0, 0.0]);
                }
                game.native_draw_item(draw, &stack, DisplayContext::Ground, None, pos[0] ^ pos[2] ^ (k as i32) ^ (c as i32));
                draw.pop();
            }
        }
        return;
    }
    if block == SPOUT {
        let fl = get_text(&entity.nbt, "fl");
        let amt = get_int(&entity.nbt, "fa", 0);
        if matches!(fl.as_str(), "water" | "lava" | "milk") && amt > 0 {
            // the fluid inside the spout, seen through its window (SpoutRenderer: x and z 2.5 to 13.5 pixels, from 2.5 pixels up 7 pixels at most)
            let level = (amt as f32 / SPOUT_CAP as f32).clamp(0.175, 1.0);
            let sy = 7.0 * level / 15.98;
            draw.push();
            draw.translate([0.0411, 2.5 / 16.0, 0.0411]);
            draw.scale([0.9167, sy, 0.9167]);
            game.native_draw_block(draw, "create:fluid_level_part", &[("ext", "0"), ("fluid", fl.as_str()), ("level", "8")]);
            draw.pop();
        }
        // SpoutRenderer: `left` is processingTicks (20 down to 0, -1 when idle). The stream is a box 1.2 blocks
        // long under the spout whose width follows radius = (2p - 1)^2 - 1 (p runs 0 to 1 between 15 and 5 ticks
        // left); the three nozzle rings telescope up by 3/32 each by `squeeze`.
        let sf = get_text(&entity.nbt, "sf");
        let working = get_int(&entity.nbt, "sw", 0) == 1;
        // The drawing keeps its own clock (the server's tick count is not this game's): it notes when it first saw the
        // spout working, and when the fluid level last dropped by a bucket (a fill, seen even without the flag).
        let now_f = draw.game_time as f32 + draw.partial;
        let fa_now = get_int(&entity.nbt, "fa", 0);
        let (started, filled) = match SPOUT_ANIM.lock() {
            Ok(mut g) => {
                let e = g.get_or_insert_with(HashMap::new).entry(pos).or_insert((-1.0e9, fa_now, -1.0e9));
                if working {
                    if e.0 < -1.0e8 || now_f < e.0 {
                        e.0 = now_f;
                    }
                } else {
                    e.0 = -1.0e9;
                }
                if fa_now + 500 <= e.1 {
                    e.2 = now_f;
                }
                e.1 = fa_now;
                (e.0, e.2)
            }
            Err(_) => (-1.0e9, -1.0e9),
        };
        let since_fill = now_f - filled;
        let left = if working {
            20.0 - (now_f - started)
        } else if (0.0..5.0).contains(&since_fill) {
            // a fill seen only by the level is the 15th of the 20 ticks: the nozzle goes back down
            5.0 - since_fill
        } else {
            -1.0
        };
        // the window game makes the particles from what this drawing hands over
        fx_register(pos, &entity.nbt);
        let p = (1.0 - (left - 5.0) / 10.0).clamp(0.0, 1.0);
        let radius = if working && !sf.is_empty() { (2.0 * p - 1.0) * (2.0 * p - 1.0) - 1.0 } else { 0.0 };
        let squeeze = if left < 0.0 {
            0.0
        } else if left < 2.0 {
            -left / 2.0
        } else if left < 10.0 {
            -1.0
        } else {
            radius
        };
        for (i, part) in ["create:spout_top_part", "create:spout_middle_part", "create:spout_bottom_part"].iter().enumerate() {
            draw.push();
            draw.translate([0.0, -3.0 * squeeze / 32.0 * i as f32, 0.0]);
            game.native_draw_block(draw, part, &[]);
            draw.pop();
        }
        if working && matches!(sf.as_str(), "water" | "lava" | "milk") && radius < -0.001 && left >= 0.0 {
            // the model is 3 pixels wide and reaches from 2 pixels up to 8.5 down; Java's box is |radius| pixels
            // wide and runs from the spout's foot to 1.2 blocks under it
            let width = (-radius / 3.0).max(0.01);
            draw.push();
            draw.translate([0.5, 0.125, 0.5]);
            draw.scale([width, 1.325 / 0.65625, width]);
            draw.translate([-0.5, -0.125, -0.5]);
            game.native_draw_block(draw, "create:spout_stream_part", &[("fluid", sf.as_str())]);
            draw.pop();
        }
        return;
    }
    if block == GLASS {
        let fl = get_text(&entity.nbt, "ff");
        let Some(a) = game.native_block_state_property(state, "axis") else { return };
        let Some(axis) = parse_axis(&a.to_string()) else { return };
        if fl.is_empty() {
            draw.keep();
            return;
        }
        let dir = DIRS[(get_int(&entity.nbt, "fd", 0).clamp(0, 5)) as usize];
        let t = draw.game_time as f64 + f64::from(draw.partial);
        let mut frame = ((t * 0.8) as i64).rem_euclid(8);
        if dir[axis] < 0 {
            frame = 7 - frame;
        }
        let frame = frame.to_string();
        game.native_draw_block(draw, "create:pipe_flow_part", &[("axis", axis_char(axis)), ("fluid", fl.as_str()), ("frame", frame.as_str())]);
        return;
    }
    if block == DRAIN {
        let mut fl = get_text(&entity.nbt, "fl");
        let mut amt = get_int(&entity.nbt, "fa", 0);
        let hi = get_text(&entity.nbt, "hi");
        if !hi.is_empty() {
            let el = draw.game_time as f32 + draw.partial - get_int(&entity.nbt, "ht", 0) as f32;
            let prog = (el / DRAIN_TIME as f32).clamp(0.0, 1.0);
            let tilt = (el / 10.0).clamp(0.0, 1.0) * 75.0;
            let stack = ItemStack { item: Arc::from(hi.as_str()), count: 1, damage: 0, extra: None };
            draw.push();
            draw.translate([0.5, 1.0, 0.5]);
            draw.rotate_about([0.0, 0.0, 1.0], -tilt, [0.0, 0.0, 0.0]);
            game.native_draw_item(draw, &stack, DisplayContext::Ground, None, pos[0] ^ pos[2]);
            draw.pop();
            if let Some(f) = bucket_fluid(&hi) {
                if el >= 8.0 {
                    game.native_draw_block(draw, "create:pour_part", &[("fluid", f)]);
                }
                if fl.is_empty() {
                    fl = f.to_string();
                }
                amt += (BUCKET as f32 * prog) as i32;
            }
        }
        if amt > 0 && !fl.is_empty() {
            let level = ((amt * 8 + SPOUT_CAP - 1) / SPOUT_CAP).clamp(1, 8).to_string();
            game.native_draw_block(draw, "create:drain_fluid_part", &[("fluid", fl.as_str()), ("level", level.as_str())]);
        }
        return;
    }
    if block == PIPE {
        for d in DIRS.iter() {
            if !pipe_open(game, pos, *d) {
                continue;
            }
            // The block's own model already draws the arm of every connection (the same 8x8x4 box as the
            // "connection" and "rim_connector" parts): drawing it again on top made the two fight over the same
            // faces and flicker. Only what the model does not have is drawn here.
            let parts: &[&str] = match pipe_attachment(game, pos, *d) {
                1 | 2 => &[],
                3 => &["rim"],
                _ => &["drain"],
            };
            for kind in parts {
                game.native_draw_block(draw, "create:pipe_attach_part", &[("facing", dir_name(*d)), ("kind", *kind)]);
            }
        }
        return;
    }
    if block == HOSE {
        let Some(f) = game.native_block_state_property(state, "facing") else { return };
        let f = f.to_string();
        let Some(front) = parse_dir(&f) else { return };
        let speed = f64::from(get_f32(&entity.nbt, "speed"));
        let l = get_f32(&entity.nbt, "hl") + ((speed / 500.0) as f32) * draw.partial;
        let l = l.clamp(0.0, HOSE_MAX);
        let axis = axis_of(cw(front));
        let mut about = [0.0f32; 3];
        about[axis] = 1.0;
        draw.push();
        draw.rotate_about(about, (speed * 0.3 * (draw.game_time as f64 + f64::from(draw.partial))) as f32 % 360.0, [0.5, 0.5, 0.5]);
        game.native_draw_block(draw, "create:hose_coil_part", &[("facing", f.as_str())]);
        draw.pop();
        half_shaft(game, pos, cw(front), speed, draw);
        let whole = l.floor() as i32;
        let part = l - whole as f32;
        for k in 1..=whole {
            if game.native_block([pos[0], pos[1] - k, pos[2]]) == ROPE {
                continue;
            }
            draw.push();
            draw.translate([0.0, -(k as f32), 0.0]);
            game.native_draw_block(draw, "create:hose_rope_part", &[]);
            draw.pop();
        }
        if part > 0.01 {
            draw.push();
            draw.translate([0.0, -l, 0.0]);
            game.native_draw_block(draw, "create:hose_rope_part", &[]);
            draw.pop();
        }
        if part > 0.01 || game.native_block([pos[0], pos[1] - 1 - whole, pos[2]]) != MAGNET {
            draw.push();
            draw.translate([0.0, -(l + 1.0), 0.0]);
            game.native_draw_block(draw, "create:hose_magnet_part", &[]);
            draw.pop();
        }
        return;
    }
    if block == TANK {
        let fl = get_text(&entity.nbt, "fl");
        let amt = get_int(&entity.nbt, "fa", 0);
        if amt > 0 && !fl.is_empty() {
            let level = ((amt * 8 + TANK_CAP - 1) / TANK_CAP).clamp(1, 8).to_string();
            let mut ext = 0;
            let layer = tank_layer(game, pos);
            for (bit, d) in [[-1, 0, 0], [1, 0, 0], [0, 0, -1], [0, 0, 1]].iter().enumerate() {
                if layer.contains(&add3(pos, *d)) {
                    ext |= 1 << bit;
                }
            }
            let has = |k: &str| game.native_block_state_property(state, k).map(|v| v.to_string() == "true").unwrap_or(false);
            if has("bottom") {
                ext |= 16;
            }
            if has("top") {
                ext |= 32;
            }
            let ext = ext.to_string();
            game.native_draw_block(draw, "create:fluid_level_part", &[("ext", ext.as_str()), ("fluid", fl.as_str()), ("level", level.as_str())]);
        }
        // Tanks side by side show one big cap on top and bottom: each tank draws its share of it.
        let cells = tank_layer(game, pos);
        if cells.len() > 1 {
            let minx = cells.iter().map(|c| c[0]).min().unwrap_or(pos[0]);
            let maxx = cells.iter().map(|c| c[0]).max().unwrap_or(pos[0]);
            let minz = cells.iter().map(|c| c[2]).min().unwrap_or(pos[2]);
            let maxz = cells.iter().map(|c| c[2]).max().unwrap_or(pos[2]);
            let (w, d) = (maxx - minx + 1, maxz - minz + 1);
            if cells.len() as i32 == w * d && w <= 3 && d <= 3 {
                let ux = w.to_string() + "_" + &(pos[0] - minx).to_string();
                let uz = d.to_string() + "_" + &(pos[2] - minz).to_string();
                let top = game.native_block_state_property(state, "top").map(|v| v.to_string() == "true").unwrap_or(false);
                let bottom = game.native_block_state_property(state, "bottom").map(|v| v.to_string() == "true").unwrap_or(false);
                if top {
                    game.native_draw_block(draw, "create:tank_cap_part", &[("face", "up"), ("ux", ux.as_str()), ("uz", uz.as_str())]);
                }
                if bottom {
                    game.native_draw_block(draw, "create:tank_cap_part", &[("face", "down"), ("ux", ux.as_str()), ("uz", uz.as_str())]);
                }
            }
        }
        return;
    }
    if block == VALVE {
        let Some(f) = game.native_block_state_property(state, "facing") else { return };
        let Some(front) = parse_dir(&f.to_string()) else { return };
        let first = game.native_block_state_property(state, "axis_along_first").map(|v| v.to_string() == "true").unwrap_or(false);
        let speed = f64::from(get_f32(&entity.nbt, "speed"));
        through_shaft(game, pos, valve_axis(axis_of(front), first), speed, draw);
        if speed == 0.0 {
            draw.keep();
        }
        return;
    }
    if block == "create:belt" {
        // the belt cell is a solid block with no light of its own: take the brightest cell around it
        draw.light = open_light(game, pos);
        let Some(f) = game.native_block_state_property(state, "facing") else { return };
        let f = f.to_string();
        let Some(front) = parse_dir(&f) else { return };
        let part = game.native_block_state_property(state, "part").map(|v| v.to_string()).unwrap_or_default();
        let slope = game.native_block_state_property(state, "slope").map(|v| v.to_string()).unwrap_or_default();
        let slope_name = match slope.as_str() {
            "upward" => "up",
            "downward" => "down",
            "vertical" => "vertical",
            _ => "flat",
        };
        let flip_v = if slope == "vertical" { f64::from(front[0] - front[2]) } else { f64::from(belt_flip(front)) };
        let speed = f64::from(get_f32(&entity.nbt, "speed"));
        if part == "start" || part == "middle" || part == "end" || part == "pulley" {
            // the moving belt shows on top of the casing too (the casing box is lower than the belt surface)
            {
                let part = if part == "pulley" { "middle".to_string() } else { part.clone() };
                // The belt surface is one of sixteen pictures, each shifted a pixel further along the belt.
                let t = draw.game_time as f64 + f64::from(draw.partial);
                let flip = if slope == "down" { -flip_v } else { flip_v };
                let frame = ((-flip * t * speed / 30.0).floor() as i64).rem_euclid(16).to_string();
                let dye = get_text(&entity.nbt, "bc");
                let color = if dye.is_empty() { "none" } else { dye.as_str() };
                game.native_draw_block(
                    draw,
                    "create:belt_part",
                    &[("facing", f.as_str()), ("part", part.as_str()), ("frame", frame.as_str()), ("color", color), ("slope", slope_name)],
                );
            }
        }
        if part != "middle" {
            let a = axis_of(front);
            through_shaft(game, pos, if a == 0 { 2 } else { 0 }, speed, draw);
        }
        // the items riding this piece, moving on between ticks
        let now = draw.game_time as f64 + f64::from(draw.partial);
        let (shown, seen) = belt_view(pos, &entity.nbt, now);
        let elapsed = (now - seen).clamp(0.0, 30.0);
        for b in shown {
            let mut pf = f64::from(b.p);
            if b.moving {
                pf += speed / 480.0 * flip_v * elapsed;
            }
            // a moving item goes on a little past the end of the piece until the next one has it
            let reach = if b.moving && slope != "vertical" { 0.2 } else { 0.0 };
            let p = pf.clamp(-reach, 1.0 + reach) as f32;
            let line = axis_of(front);
            let mut at = [0.5, BELT_TOP, 0.5];
            at[line] = if front[line] > 0 { p } else { 1.0 - p };
            match slope.as_str() {
                "upward" | "downward" => at[1] = belt_slope_y(slope == "upward", part.as_str(), p),
                "vertical" => {
                    at[line] = 0.5 + front[line] as f32 * 0.36;
                    at[1] = p;
                }
                _ => {}
            }
            let stack = ItemStack { item: Arc::from(b.item.as_str()), count: b.count, damage: 0, extra: None };
            let is_block = game.pack.assets.registry.default_state(&b.item).is_some();
            for k in 0..stack_copies(b.count) {
                let o = copy_offset(k, is_block);
                draw.push();
                draw.translate([at[0] + o[0], at[1] + o[1], at[2] + o[2]]);
                // on a slope the item leans with it: the belt rises (or falls) along its front
                // (Create's BeltRenderer: only where the belt really rises, so not on the flat first half
                // block of the start piece or the flat last half block of the end piece)
                let on_ramp = match part.as_str() {
                    "start" => p >= 0.5,
                    "end" => p <= 0.5,
                    _ => true,
                };
                if (slope == "upward" || slope == "downward") && on_ramp {
                    let lean = if slope == "upward" { BELT_SLOPE_LEAN } else { -BELT_SLOPE_LEAN };
                    draw.rotate_about([-front[2] as f32, 0.0, front[0] as f32], lean, [0.0, 0.0, 0.0]);
                }
                if !is_block {
                    // a flat item on a slope would lie in the belt's own surface and vanish into it: it rides a little
                    // above it (along the up of the leaned item)
                    if slope == "upward" || slope == "downward" {
                        draw.translate([0.0, 0.03, 0.0]);
                    }
                    draw.rotate_about([1.0, 0.0, 0.0], 90.0, [0.0, 0.0, 0.0]);
                }
                game.native_draw_item(draw, &stack, DisplayContext::Ground, None, pos[0] ^ pos[2] ^ (b.p * 100.0) as i32 ^ (k as i32));
                draw.pop();
            }
        }
        if speed == 0.0 {
            draw.keep();
        }
        return;
    }
    if matches!(block, "create:encased_chain_drive" | "create:adjustable_chain_gearshift") {
        let Some(value) = game.native_block_state_property(state, "axis") else { return };
        let Some(axis) = parse_axis(&value.to_string()) else { return };
        let speed = f64::from(get_f32(&entity.nbt, "speed"));
        chain_shaft(game, axis, speed, draw);
        if speed == 0.0 {
            draw.keep();
        }
        return;
    }
    if block == "create:millstone" {
        let speed = f64::from(get_f32(&entity.nbt, "speed"));
        let t = draw.game_time as f64 + f64::from(draw.partial);
        draw.push();
        draw.rotate_about([0.0, 1.0, 0.0], ((speed * 0.3 * t) % 360.0) as f32, [0.5, 0.5, 0.5]);
        game.native_draw_block(draw, "create:millstone_inner_part", &[]);
        draw.pop();
        if speed.abs() >= 1.0 {
            fx_register(pos, &entity.nbt);
            if let Some((item, _)) = pair_list(&entity.nbt, "mi").first() {
                crumbs(game, draw, item, [0.5, 1.0, 0.5], 7, pos[0] * 31 + pos[2]);
            }
        }
        if speed == 0.0 {
            draw.keep();
        }
        return;
    }
    if block == "create:crushing_wheel" {
        let Some(value) = game.native_block_state_property(state, "axis") else { return };
        let value = value.to_string();
        let Some(axis) = parse_axis(&value) else { return };
        let speed = f64::from(get_f32(&entity.nbt, "speed"));
        let t = draw.game_time as f64 + f64::from(draw.partial);
        let mut about = [0.0f32; 3];
        about[axis] = 1.0;
        draw.push();
        draw.rotate_about(about, ((speed * 0.3 * t) % 360.0) as f32, [0.5, 0.5, 0.5]);
        game.native_draw_block(draw, "create:crushing_wheel_part", &[("axis", value.as_str())]);
        draw.pop();
        if speed.abs() >= 1.0 {
            fx_register(pos, &entity.nbt);
            if let Some((item, _, _)) = triple_list(&entity.nbt, "cq").first() {
                if let Some(g) = crusher_gap_view(game, pos, axis) {
                    let at = [(g[0] - pos[0]) as f32 + 0.5, (g[1] - pos[1]) as f32 + 1.0, (g[2] - pos[2]) as f32 + 0.5];
                    crumbs(game, draw, item, at, 8, pos[0] * 31 + pos[2]);
                }
            }
        }
        if speed == 0.0 {
            draw.keep();
        }
        return;
    }
    if block == "create:mechanical_crafter" {
        let Some(value) = game.native_block_state_property(state, "facing") else { return };
        let Some(front) = parse_dir(&value.to_string()) else { return };
        let speed = f64::from(get_f32(&entity.nbt, "speed"));
        let axis = axis_of(front);
        let mut about = [0.0f32; 3];
        about[axis] = 1.0;
        draw.push();
        draw.rotate_about(about, spin_degrees(pos, axis, speed, draw), [0.5, 0.5, 0.5]);
        game.native_draw_block(draw, "create:cogwheel_shaftless_part", &[("axis", axis_char(axis))]);
        draw.pop();
        let facing_text = value.to_string();
        let pointing = game.native_block_state_property(state, "pointing").unwrap_or("up").to_string();
        game.native_draw_block(
            draw,
            "create:crafter_arrow_part",
            &[("facing", facing_text.as_str()), ("pointing", pointing.as_str())],
        );
        let shown = pair_list(&entity.nbt, "co").first().cloned().or_else(|| pair_list(&entity.nbt, "ci").first().cloned());
        if let Some((item, count)) = shown.as_ref() {
            let stack = ItemStack { item: Arc::from(item.as_str()), count: *count, damage: 0, extra: None };
            // sliding along the arrows to the last crafter, then shrinking away into it
            let now = game.ticks as f64 + f64::from(draw.partial);
            let stamp = f64::from(get_int(&entity.nbt, "cs", 0));
            let cp = get_int(&entity.nbt, "cp", 0);
            let mut slide = [0.0f32; 3];
            // MechanicalCrafterRenderer: the item is a flat sprite at half size on the face, 0.58 out
            let mut grow = 0.5f32;
            if cp > 0 && now - stamp < 15.0 && pair_list(&entity.nbt, "co").is_empty() {
                let pct = ((f64::from(cp) + f64::from(get_int(&entity.nbt, "cr", 0)) / 5.0 * (now - stamp)).min(100.0)) / 100.0;
                // the first half of the work is the slide along the arrows, the second half the shrinking
                let t = (pct * 2.0).min(1.0) * f64::from(get_int(&entity.nbt, "ch", 1).max(1));
                let mut cur = pos;
                let mut done = 0.0f64;
                for _ in 0..9 {
                    let Some((f2, d)) = crafter_at(game, cur) else { break };
                    if f2 != front {
                        break;
                    }
                    let next = add3(cur, d);
                    match crafter_at(game, next) {
                        Some((f3, _)) if f3 == front => {}
                        _ => break,
                    }
                    let step = (t - done).clamp(0.0, 1.0) as f32;
                    for a in 0..3 {
                        slide[a] += d[a] as f32 * step;
                    }
                    done += 1.0;
                    if t <= done {
                        break;
                    }
                    cur = next;
                }
                grow = 0.5 * (1.0 - (pct * 2.0 - 1.0).clamp(0.0, 1.0)).max(0.02) as f32;
            }
            draw.push();
            draw.translate([0.5 + front[0] as f32 * 0.58 + slide[0], 0.5 + slide[1], 0.5 + front[2] as f32 * 0.58 + slide[2]]);
            let deg = match front {
                [0, 0, -1] => 0.0,
                [0, 0, 1] => 180.0,
                [1, 0, 0] => -90.0,
                _ => 90.0,
            };
            draw.rotate_about([0.0, 1.0, 0.0], deg, [0.0, 0.0, 0.0]);
            draw.scale([grow, grow, grow]);
            game.native_draw_item(draw, &stack, DisplayContext::Fixed, None, pos[0] ^ pos[2]);
            draw.pop();
        }
        if speed == 0.0 {
            draw.keep();
        }
        return;
    }
    if block == DEPLOYER {
        deployer_submit(game, pos, state, entity, draw);
        return;
    }
    if block == "create:mechanical_piston" || block == "create:sticky_mechanical_piston" {
        let Some(value) = game.native_block_state_property(state, "facing") else { return };
        let Some(front) = parse_dir(&value.to_string()) else { return };
        let first = game.native_block_state_property(state, "axis_along_first").map(|v| v == "true").unwrap_or(false);
        let mut node = Node::new(Kind::Piston, axis_of(front), front);
        node.first = first;
        let speed = f64::from(get_f32(&entity.nbt, "speed"));
        through_shaft(game, pos, node.chain_axis(), speed, draw);
        let smooth = get_int(&entity.nbt, "psm", 0) == 1;
        if smooth {
            // the head glides: it is drawn here, between the whole blocks, with the pole that follows it
            let ext = get_int(&entity.nbt, "pext", 0);
            let mut prog = get_f32(&entity.nbt, "ppg").clamp(0.0, 1.0);
            if get_int(&entity.nbt, "pmv", 0) == 1 {
                let sign = if front[axis_of(front)] < 0 { -1.0f32 } else { 1.0f32 };
                let rate = (speed as f32 * sign / 512.0).clamp(-0.49, 0.49);
                prog = (prog + rate * draw.partial as f32).clamp(0.0, 1.0);
            }
            let face = dir_name(front);
            let ty = if block == "create:sticky_mechanical_piston" { "sticky" } else { "normal" };
            let d = [front[0] as f32, front[1] as f32, front[2] as f32];
            // The poles are one chain that slides along with the head: those still behind the piston, the one inside
            // it and those already out in front (their blocks stand, unseen, one block behind this).
            let rear = get_int(&entity.nbt, "prr", 0);
            let mut cells: Vec<i32> = (1..=rear).map(|k| -k).collect();
            if ext >= 1 {
                cells.push(0);
            }
            cells.extend(1..ext);
            for c in cells {
                let at = c as f32 + prog;
                draw.push();
                draw.translate([d[0] * at, d[1] * at, d[2] * at]);
                game.native_draw_block(draw, "create:piston_extension_pole", &[("facing", face), ("hidden", "false")]);
                draw.pop();
            }
            let e = ext as f32 + prog;
            draw.push();
            draw.translate([d[0] * e, d[1] * e, d[2] * e]);
            game.native_draw_block(draw, "create:mechanical_piston_head", &[("facing", face), ("type", ty), ("hidden", "false")]);
            draw.pop();
            // what the head is pushing or pulling rides with it
            let cb = get_text(&entity.nbt, "pcb");
            if !cb.is_empty() {
                let off = if get_int(&entity.nbt, "pcd", 0) < 0 { prog - 1.0 } else { prog };
                for m in moved_decode(&cb) {
                    let props: Vec<(&str, &str)> = m.props.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect();
                    draw.push();
                    draw.translate([m.at[0] as f32 + d[0] * off, m.at[1] as f32 + d[1] * off, m.at[2] as f32 + d[2] * off]);
                    game.native_draw_block(draw, &m.name, &props);
                    draw.pop();
                }
            }
        } else if speed == 0.0 {
            draw.keep();
        }
        return;
    }
    if block == "create:mechanical_saw" {
        let Some(value) = game.native_block_state_property(state, "facing") else { return };
        let value = value.to_string();
        let Some(front) = parse_dir(&value) else { return };
        let first = game.native_block_state_property(state, "axis_along_first").map(|v| v == "true").unwrap_or(false);
        let flipped = game.native_block_state_property(state, "flipped").unwrap_or("false").to_string();
        let mut node = Node::new(Kind::Saw, axis_of(front), front);
        node.first = first;
        let speed = f64::from(get_f32(&entity.nbt, "speed"));
        if front[1] == 0 {
            half_shaft(game, pos, neg(front), speed, draw);
        } else {
            through_shaft(game, pos, node.saw_axis(), speed, draw);
        }
        if let Some((item, count)) = pair_list(&entity.nbt, "si").first() {
            let stack = ItemStack { item: Arc::from(item.as_str()), count: *count, damage: 0, extra: None };
            let is_block = game.pack.assets.registry.default_state(item).is_some();
            let along = (get_int(&entity.nbt, "sp", 0) as f32 / 100.0 - 0.5) * 0.9;
            let sign = if speed < 0.0 { -1.0f32 } else { 1.0f32 };
            let (dx, dz) = if first { (0.0f32, -sign) } else { (sign, 0.0f32) };
            for k in 0..stack_copies(*count) {
                let o = copy_offset(k, is_block);
                draw.push();
                draw.translate([0.5 + dx * along + o[0], BELT_TOP + o[1], 0.5 + dz * along + o[2]]);
                if !is_block {
                    draw.rotate_about([1.0, 0.0, 0.0], 90.0, [0.0, 0.0, 0.0]);
                }
                game.native_draw_item(draw, &stack, DisplayContext::Ground, None, pos[0] ^ pos[2] ^ (k as i32));
                draw.pop();
            }
        }
        if speed.abs() >= 1.0 {
            fx_register(pos, &entity.nbt);
            let seed = pos[0] * 31 + pos[2];
            if let Some((item, _)) = pair_list(&entity.nbt, "si").first() {
                crumbs(game, draw, item, [0.5, BELT_TOP + 0.05, 0.5], 6, seed);
            }
            // a log being sawn: the crack grows over it and wood chips fly off it
            let bp = get_int(&entity.nbt, "bp", 0);
            if bp > 0 {
                let target = [get_int(&entity.nbt, "bx", pos[0]), get_int(&entity.nbt, "by", pos[1]), get_int(&entity.nbt, "bz", pos[2])];
                let off = [(target[0] - pos[0]) as f32, (target[1] - pos[1]) as f32, (target[2] - pos[2]) as f32];
                let log = game.native_block(target);
                crumbs(game, draw, &log, [off[0] + 0.5, off[1] + 0.5, off[2] + 0.5], 6, seed + 7);
            }
        }
        let mode = if speed > 0.5 {
            "active"
        } else if speed < -0.5 {
            "reversed"
        } else {
            "inactive"
        };
        game.native_draw_block(
            draw,
            "create:saw_blade_part",
            &[
                ("axis_along_first", if first { "true" } else { "false" }),
                ("facing", value.as_str()),
                ("flipped", flipped.as_str()),
                ("mode", mode),
            ],
        );
        if speed == 0.0 {
            draw.keep();
        }
        return;
    }
    if block == PSI_BLOCK {
        psi_submit(game, state, entity, draw);
        return;
    }
    if matches!(block, "create:mechanical_bearing" | "create:windmill_bearing") {
        bearing_submit(game, pos, block, state, entity, draw);
        return;
    }
    if matches!(block, "create:mechanical_drill" | "create:mechanical_press" | "create:encased_fan") {
        extra_shafts(game, pos, block, state, entity, draw);
    }
    if block == "create:mechanical_drill" && f64::from(get_f32(&entity.nbt, "speed")).abs() >= 1.0 {
        // the block being drilled: the crack grows over it and bits of it fly off, as with the saw
        fx_register(pos, &entity.nbt);
        let bp = get_int(&entity.nbt, "bp", 0);
        if bp > 0 {
            let target = [get_int(&entity.nbt, "bx", pos[0]), get_int(&entity.nbt, "by", pos[1]), get_int(&entity.nbt, "bz", pos[2])];
            let off = [(target[0] - pos[0]) as f32, (target[1] - pos[1]) as f32, (target[2] - pos[2]) as f32];
            let hit = game.native_block(target);
            crumbs(game, draw, &hit, [off[0] + 0.5, off[1] + 0.5, off[2] + 0.5], 6, pos[0] * 31 + pos[2] + 7);
        }
    }
    if matches!(block, "create:gearbox" | "create:vertical_gearbox" | "create:clutch" | "create:gearshift" | "create:sequenced_gearshift") {
        submit_halves(game, pos, block, state, entity, draw);
        return;
    }
    // (part, state property of the block, property of the part, 0 spin / 1 press / 2 wheel)
    let (part, prop, part_prop, anim) = match block {
        "create:shaft" => ("create:shaft_part", "axis", "axis", 0),
        "create:cogwheel" => ("create:cogwheel_part", "axis", "axis", 0),
        "create:large_cogwheel" => ("create:large_cogwheel_part", "axis", "axis", 0),
        "create:creative_motor" => ("create:motor_shaft_part", "facing", "facing", 0),
        "create:hand_crank" => ("create:hand_crank_handle_part", "facing", "facing", 0),
        "create:mechanical_drill" => ("create:drill_head_part", "facing", "facing", 0),
        "create:encased_fan" => ("create:fan_propeller_part", "facing", "facing", 0),
        "create:mechanical_press" => ("create:press_head_part", "facing", "facing", 1),
        "create:water_wheel" => ("create:water_wheel_wheel_part", "facing", "axis", 2),
        POWERED_SHAFT => ("create:shaft_part", "axis", "axis", 0),
        "create:mechanical_pump" => ("create:pump_cog_part", "facing", "axis", 3),
        _ => return,
    };
    let Some(value) = game.native_block_state_property(state, prop) else { return };
    let value = value.to_string();
    let axis = if prop == "axis" {
        parse_axis(&value)
    } else {
        parse_dir(&value).map(axis_of)
    };
    let Some(axis) = axis else { return };
    let part_value = if anim >= 2 { axis_char(axis).to_string() } else { value.clone() };
    let speed = f64::from(get_f32(&entity.nbt, "speed"));
    let t = draw.game_time as f64 + f64::from(draw.partial);
    let degrees = (speed * 0.3 * t) % 360.0;
    draw.push();
    if anim == 1 {
        if speed.abs() >= 1.0 {
            fx_register(pos, &entity.nbt);
        }
        let phase = f64::from(get_f32(&entity.nbt, "pp"));
        let dy = -0.6 * (1.0 - phase.to_radians().cos());
        draw.translate([0.0, dy as f32, 0.0]);
    } else {
        let mut about = [0.0f32; 3];
        about[axis] = 1.0;
        let across: i32 = (0..3).filter(|i| *i != axis).map(|i| pos[i]).sum();
        let mut offset = if block == "create:large_cogwheel" { 11.25 } else { 0.0 };
        if across % 2 == 0 {
            offset = 22.5;
        }
        draw.rotate_about(about, degrees as f32 + offset, [0.5, 0.5, 0.5]);
    }
    game.native_draw_block(draw, part, &[(part_prop, part_value.as_str())]);
    draw.pop();
    if anim == 2 {
        for sgn in [-1, 1] {
            let mut d = [0; 3];
            d[axis] = sgn;
            let mut about = [0.0f32; 3];
            about[axis] = 1.0;
            draw.push();
            draw.rotate_about(about, degrees as f32, [0.5, 0.5, 0.5]);
            game.native_draw_block(draw, "create:motor_shaft_part", &[("facing", dir_name(d))]);
            draw.pop();
        }
    }
    if speed == 0.0 {
        draw.keep();
    }
}

// The back shaft of a bearing turns with its speed. The top plate and everything the bearing carries are
// drawn turned about the bearing axis through the block centre: the angle is added up here, on the
// drawing side, from the speed, so the picture stays smooth when the speed changes.
fn bearing_submit(
    game: &Game<'_>,
    pos: [i32; 3],
    block: &str,
    state: BlockStateId,
    entity: &ModBlockEntity,
    draw: &mut BlockEntityDraw,
) {
    let Some(value) = game.native_block_state_property(state, "facing") else { return };
    let f = value.to_string();
    let Some(front) = parse_dir(&f) else { return };
    let axis = axis_of(front);
    let speed = f64::from(get_f32(&entity.nbt, "speed"));
    half_shaft(game, pos, neg(front), speed, draw);
    // a contraption held by a breaking drill or a storage interface stands still while the shaft turns
    let stalled = get_int(&entity.nbt, "stl", 0) == 1 && get_int(&entity.nbt, "run", 0) == 1;
    // what the shaft turns at: the drills and saws on the contraption keep spinning while it stands still
    // (Create stalls the contraption, not the actors' own kinetics), so they use this and not `speed`
    // while the contraption is held by a breaking drill the shaft reads zero: the last real speed keeps the bits turning
    let drive = {
        static LAST_DRIVE: Mutex<Option<HashMap<[i32; 3], f64>>> = Mutex::new(None);
        let mut kept = speed;
        if let Ok(mut g) = LAST_DRIVE.lock() {
            let map = g.get_or_insert_with(HashMap::new);
            if speed != 0.0 {
                map.insert(pos, speed);
            } else if stalled {
                kept = map.get(&pos).copied().unwrap_or(0.0);
            } else {
                map.remove(&pos);
            }
        }
        kept
    };
    let speed = if stalled { 0.0 } else { speed };
    let plate = if block == "create:windmill_bearing" {
        "create:windmill_bearing_top_part"
    } else {
        "create:mechanical_bearing_top_part"
    };
    let running = get_int(&entity.nbt, "run", 0) == 1;
    let mut about = [0.0f32; 3];
    about[axis] = 1.0;
    if !running {
        // what the client kept of the last run is forgotten, so the next run starts from the angle the
        // server starts it at (a new run of the same blocks otherwise went on from where the last one ended)
        if let Ok(mut guard) = SHOWN.lock() {
            if let Some(map) = guard.as_mut() {
                map.remove(&pos);
            }
        }
        game.native_draw_block(draw, plate, &[("facing", f.as_str())]);
        if speed == 0.0 {
            draw.keep();
        }
        return;
    }
    let t = draw.game_time as f64 + f64::from(draw.partial);
    let text = get_text(&entity.nbt, "cb");
    let sign = if front[axis] < 0 { -1.0 } else { 1.0 };
    let Ok(mut guard) = SHOWN.lock() else { return };
    let map = guard.get_or_insert_with(HashMap::new);
    let fresh = match map.get(&pos) {
        Some(s) => s.text != text,
        None => true,
    };
    if fresh {
        let start = f64::from(get_f32(&entity.nbt, "ang"));
        let blocks = moved_decode(&text);
        let mut radius = 0.0f32;
        for m in &blocks {
            let d = ((m.at[0] * m.at[0] + m.at[1] * m.at[1] + m.at[2] * m.at[2]) as f32).sqrt();
            if d > radius {
                radius = d;
            }
        }
        map.insert(
            pos,
            Shown { t, angle: start, text: text.clone(), blocks, speed, sign, axis, radius: radius + 1.0, fresh: 0, cells: HashMap::new() },
        );
    }
    let Some(shown) = map.get_mut(&pos) else { return };
    let dt = (t - shown.t).clamp(0.0, 40.0);
    shown.angle = if stalled {
        // eases to the angle the server stopped at instead of jumping there
        let target = f64::from(get_f32(&entity.nbt, "ang"));
        let mut diff = (target - shown.angle).rem_euclid(360.0);
        if diff > 180.0 {
            diff -= 360.0;
        }
        let k = 1.0 - 0.55f64.powf(dt.max(0.05));
        (shown.angle + diff * k).rem_euclid(360.0)
    } else {
        (shown.angle + speed * 0.3 * sign * dt) % 360.0
    };
    shown.t = t;
    shown.speed = speed;
    shown.sign = sign;
    shown.fresh = 6;
    draw.push();
    draw.rotate_about(about, shown.angle as f32, [0.5, 0.5, 0.5]);
    game.native_draw_block(draw, plate, &[("facing", f.as_str())]);
    let psx = psx_decode(&get_text(&entity.nbt, "psx"));
    for (idx, m) in shown.blocks.iter().enumerate() {
        let props: Vec<(&str, &str)> = m.props.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect();
        draw.push();
        draw.translate([m.at[0] as f32, m.at[1] as f32, m.at[2] as f32]);
        game.native_draw_block(draw, &m.name, &props);
        if m.name == SAW_BLOCK {
            // the blade, working while the contraption moves
            let prop = |k: &str, d: &str| -> String {
                m.props.iter().find(|(a, _)| a == k).map(|(_, v)| v.clone()).unwrap_or_else(|| d.to_string())
            };
            let mode = if drive > 0.0 { "active" } else if drive < 0.0 { "reversed" } else { "inactive" };
            let first = prop("axis_along_first", "false");
            let flipped = prop("flipped", "false");
            let face = prop("facing", "north");
            game.native_draw_block(
                draw,
                "create:saw_blade_part",
                &[("axis_along_first", first.as_str()), ("facing", face.as_str()), ("flipped", flipped.as_str()), ("mode", mode)],
            );
        }
        if m.name == DRILL_BLOCK {
            if let Some(face) = m.props.iter().find(|(k, _)| k == "facing") {
                if let Some(front) = parse_dir(&face.1) {
                    let mut about = [0.0f32; 3];
                    about[axis_of(front)] = 1.0;
                    draw.push();
                    // a steady spin while the contraption is assembled, as it was before; the turn direction follows the shaft
                    let dir = if drive < 0.0 { -1.0 } else { 1.0 };
                    draw.rotate_about(about, ((t * 20.0 * dir) % 360.0) as f32, [0.5, 0.5, 0.5]);
                    game.native_draw_block(draw, "create:drill_head_part", &[("facing", face.1.as_str())]);
                    draw.pop();
                }
            }
        }
        if m.name == PSI_BLOCK {
            if let Some(face) = m.props.iter().find(|(k, _)| k == "facing") {
                if let Some(front) = parse_dir(&face.1) {
                    let (quarters, gap) = psx.iter().find(|e| e.0 == idx).map(|e| (e.1, e.2)).unwrap_or((0, 0));
                    psi_plates(game, draw, &face.1, front, "create:portable_storage_interface_middle_part", psi_out(quarters, gap));
                }
            }
        }
        draw.pop();
    }
    draw.pop();
    // the crack on the block in front of each drill and saw, in the world (not turned with the contraption)
    let crk = get_text(&entity.nbt, "crk");
    for (k, part) in crk.split(';').enumerate() {
        let n: Vec<i32> = part.split(',').filter_map(|v| v.parse::<i32>().ok()).collect();
        if n.len() != 4 {
            continue;
        }
        let off = [(n[0] - pos[0]) as f32, (n[1] - pos[1]) as f32, (n[2] - pos[2]) as f32];
        let hit = game.native_block([n[0], n[1], n[2]]);
        crumbs(game, draw, &hit, [off[0] + 0.5, off[1] + 0.5, off[2] + 0.5], 6, pos[0] * 31 + pos[2] + 7 + k as i32);
    }
    if drive == 0.0 && crk.is_empty() {
        draw.keep();
    }
}

// Degrees a part turns by along its shaft at `speed` rpm: Create phase offset, set by the position across the axis.
fn spin_degrees(pos: [i32; 3], axis: usize, speed: f64, draw: &BlockEntityDraw) -> f32 {
    let t = draw.game_time as f64 + f64::from(draw.partial);
    let across: i32 = (0..3).filter(|i| *i != axis).map(|i| pos[i]).sum();
    let offset = if across % 2 == 0 { 22.5 } else { 0.0 };
    ((speed * 0.3 * t) % 360.0) as f32 + offset
}

// A whole shaft through the block along `axis` (chain drives, the press).
fn through_shaft(game: &Game<'_>, pos: [i32; 3], axis: usize, speed: f64, draw: &mut BlockEntityDraw) {
    let mut about = [0.0f32; 3];
    about[axis] = 1.0;
    draw.push();
    draw.rotate_about(about, spin_degrees(pos, axis, speed, draw), [0.5, 0.5, 0.5]);
    game.native_draw_block(draw, "create:shaft_part", &[("axis", axis_char(axis))]);
    draw.pop();
}

// The shaft of a chain drive: it turns without the half step the cogs need, so the shafts of linked
// drives stay lined up with each other as in Create.
fn chain_shaft(game: &Game<'_>, axis: usize, speed: f64, draw: &mut BlockEntityDraw) {
    let mut about = [0.0f32; 3];
    about[axis] = 1.0;
    let t = draw.game_time as f64 + f64::from(draw.partial);
    draw.push();
    draw.rotate_about(about, ((speed * 0.3 * t) % 360.0) as f32, [0.5, 0.5, 0.5]);
    game.native_draw_block(draw, "create:shaft_part", &[("axis", axis_char(axis))]);
    draw.pop();
}

// A half shaft sticking out of the block towards `d`.
fn half_shaft(game: &Game<'_>, pos: [i32; 3], d: [i32; 3], speed: f64, draw: &mut BlockEntityDraw) {
    let axis = axis_of(d);
    let mut about = [0.0f32; 3];
    about[axis] = 1.0;
    draw.push();
    draw.rotate_about(about, spin_degrees(pos, axis, speed, draw), [0.5, 0.5, 0.5]);
    game.native_draw_block(draw, "create:motor_shaft_part", &[("facing", dir_name(d))]);
    draw.pop();
}

// The drill has its shaft at the back, the press one across it.
fn extra_shafts(
    game: &Game<'_>,
    pos: [i32; 3],
    block: &str,
    state: BlockStateId,
    entity: &ModBlockEntity,
    draw: &mut BlockEntityDraw,
) {
    let Some(value) = game.native_block_state_property(state, "facing") else { return };
    let Some(front) = parse_dir(&value.to_string()) else { return };
    let speed = f64::from(get_f32(&entity.nbt, "speed"));
    if block == "create:mechanical_drill" || block == "create:encased_fan" {
        half_shaft(game, pos, neg(front), speed, draw);
    } else {
        through_shaft(game, pos, axis_of(front), speed, draw);
    }
}

// The shaft halves of a gearbox (one on each side across its axis) or of a clutch or
// gearshift (one at each end), each turning as the block does at its own port.
fn submit_halves(
    game: &Game<'_>,
    pos: [i32; 3],
    block: &str,
    state: BlockStateId,
    entity: &ModBlockEntity,
    draw: &mut BlockEntityDraw,
) {
    let Some(value) = game.native_block_state_property(state, "axis") else { return };
    let Some(axis) = parse_axis(&value.to_string()) else { return };
    let seq = block == SEQ_BLOCK;
    let axis = if seq && game.native_block_state_property(state, "vertical").map(|v| v == "true").unwrap_or(false) { 1 } else { axis };
    let modi = get_f32(&entity.nbt, "sqm");
    let src = get_parent(&entity.nbt).unwrap_or([0; 3]);
    let speed = f64::from(get_f32(&entity.nbt, "speed"));
    let t = draw.game_time as f64 + f64::from(draw.partial);
    let gearbox = block == "create:gearbox" || block == "create:vertical_gearbox";
    for a in 0..3 {
        for sgn in [-1, 1] {
            let mut d = [0; 3];
            d[a] = sgn;
            if gearbox == (a == axis) {
                continue;
            }
            let m = if gearbox {
                f64::from(gearbox_mod(src, d))
            } else if seq && src != [0; 3] && d != src {
                f64::from(modi)
            } else {
                1.0
            };
            let across: i32 = (0..3).filter(|i| *i != a).map(|i| pos[i]).sum();
            let offset = if across % 2 == 0 { 22.5 } else { 0.0 };
            let degrees = ((speed * m * 0.3 * t) % 360.0) as f32 + offset;
            let mut about = [0.0f32; 3];
            about[a] = 1.0;
            draw.push();
            draw.rotate_about(about, degrees, [0.5, 0.5, 0.5]);
            game.native_draw_block(draw, "create:motor_shaft_part", &[("facing", dir_name(d))]);
            draw.pop();
        }
    }
    if speed == 0.0 {
        draw.keep();
    }
}

// The direction the placer is looking (`getNearestLookingDirection`).
pub fn nearest_looking(yaw: f32, pitch: f32) -> [i32; 3] {
    let (y, p) = (yaw.to_radians(), pitch.to_radians());
    let v = [-y.sin() * p.cos(), -p.sin(), y.cos() * p.cos()];
    let mut best = 0;
    for i in 1..3 {
        if v[i].abs() > v[best].abs() {
            best = i;
        }
    }
    let mut d = [0; 3];
    d[best] = if v[best] >= 0.0 { 1 } else { -1 };
    d
}

fn node_from_state(level: &GameLevel<'_>, state: BlockStateId) -> Option<Node> {
    let name = level.facts.get(state).name.to_string();
    let kind = kind_of(&name)?;
    if kind == Kind::Mixer {
        // the mixer has no facing: its cog turns about the vertical axis
        return Some(Node::new(kind, 1, [0; 3]));
    }
    let props = &level.registry.state(state)?.properties;
    if kind == Kind::Millstone {
        return Some(Node::new(kind, 1, [0; 3]));
    }
    if kind == Kind::Arm {
        let ceiling = props.get("ceiling").map(|v| v == "true").unwrap_or(false);
        return Some(Node::new(kind, 1, if ceiling { [0, -1, 0] } else { [0, 1, 0] }));
    }
    if kind == Kind::Hose {
        let front = parse_dir(props.get("facing")?)?;
        return Some(Node::new(kind, axis_of(cw(front)), front));
    }
    if kind == Kind::Valve {
        let front = parse_dir(props.get("facing")?)?;
        let first = props.get("axis_along_first").map(|v| v == "true").unwrap_or(false);
        return Some(Node::new(kind, valve_axis(axis_of(front), first), front));
    }
    if kind.uses_facing() {
        let front = parse_dir(props.get("facing")?)?;
        let mut node = Node::new(kind, axis_of(front), front);
        if kind == Kind::Belt {
            node.shaft = props.get("part").map(|v| v != "middle").unwrap_or(false);
            let sl = props.get("slope").map(|v| v.to_string());
            node.slope = slope_code(sl.as_deref());
        }
        if matches!(kind, Kind::Saw | Kind::Deployer | Kind::Piston) {
            node.first = props.get("axis_along_first").map(|v| v == "true").unwrap_or(false);
        }
        Some(node)
    } else {
        let mut axis = parse_axis(props.get("axis")?)?;
        if kind == Kind::Sequenced && props.get("vertical").map(|v| v == "true").unwrap_or(false) {
            axis = 1;
        }
        let mut node = Node::new(kind, axis, [0; 3]);
        if node.is_chain() {
            node.first = props.get("axis_along_first").map(|v| v == "true").unwrap_or(false);
        }
        Some(node)
    }
}

// A new chain drive turns its chain towards a chain drive beside it that has the same axis.
// Which way the chain line of a new chain drive runs: along a neighbouring chain drive that already runs
// that way, else along one that can be turned (its shaft not along the line), else the way the player
// looks if that is across the shaft. The neighbour may face any way.
fn chain_first_for(level: &GameLevel<'_>, at: BlockPos, axis: usize, look_axis: usize) -> bool {
    let mut lines: Vec<usize> = (0..3).filter(|a| *a != axis).collect();
    if lines.len() == 2 && lines[1] == look_axis {
        lines.reverse();
    }
    for pass in 0..2 {
        for a in lines.iter() {
            for sgn in [-1, 1] {
                let mut d = [0; 3];
                d[*a] = sgn;
                let nb = BlockPos::new(at.x + d[0], at.y + d[1], at.z + d[2]);
                if let Some(n) = node_from_state(level, level.block_state(nb)) {
                    let fits = if pass == 0 { n.is_chain() && n.chain_axis() == *a } else { n.is_chain() && n.axis != *a };
                    if fits {
                        return chain_first_towards(axis, *a);
                    }
                }
            }
        }
    }
    chain_first_towards(axis, lines.first().copied().unwrap_or(0))
}

// As Create does: a block lines up with neighbours whose shaft end faces it (a facing block
// turns so its shaft end points at one); with none, shafts and cogs take the axis you are
// looking along (a cog placed on a cog copies its axis), the motor and crank point their
// shaft at you, and the drill and press face away from you. Sneaking skips the neighbour rule.
pub fn placement(
    level: &GameLevel<'_>,
    state: BlockStateId,
    context: &PlacementContext,
    answer: &mut Option<Option<BlockStateId>>,
) {
    let name = level.facts.get(state).name.to_string();
    if name == PIPE || name == TANK || name == GLASS {
        fluid_placement(level, state, context, &name, answer);
        return;
    }
    if name == PISTON_POLE {
        pole_placement(level, state, context, answer);
        return;
    }
    if name == ENGINE_BLOCK {
        // on the side of a tank it stands on the wall, on top or under it on the floor or ceiling, facing the way the player looks
        let normal = context.face.normal();
        let (face, facing) = if normal[1] > 0 {
            ("floor", nearest_looking(context.yaw, 0.0))
        } else if normal[1] < 0 {
            ("ceiling", nearest_looking(context.yaw, 0.0))
        } else {
            ("wall", normal)
        };
        let placed = level.native_state_with_property(state, "face", face);
        if let Some(s) = placed.and_then(|st| level.native_state_with_property(st, "facing", dir_name(facing))) {
            *answer = Some(Some(s));
        }
        return;
    }
    if tunnel_name(&name) {
        // a tunnel runs across the belt under it; with no belt, across the way the player looks
        let mut axis = if nearest_looking(context.yaw, 0.0)[0] != 0 { 0 } else { 2 };
        let below = BlockPos::new(context.pos.x, context.pos.y - 1, context.pos.z);
        // as in Create the tunnel's axis is the belt's; the belt is under the tunnel, or is the block that was
        // clicked (the tunnel goes on top of it)
        for at in [below, context.pos] {
            if level.facts.get(level.block_state(at)).name.to_string() == "create:belt" {
                if let Some(n) = node_from_state(level, level.block_state(at)) {
                    axis = axis_of(n.front);
                    break;
                }
            }
        }
        if let Some(s) = level.native_state_with_property(state, "axis", axis_char(axis)) {
            *answer = Some(Some(s));
        }
        return;
    }
    if funnel_brass(&name).is_some() {
        // A funnel faces away from the block it is put on; on a basin, depot or belt it starts out
        // extracting (taking things out of it), anywhere else pulling in.
        let normal = context.face.normal();
        let facing = dir_name(normal);
        let back = BlockPos::new(context.pos.x - normal[0], context.pos.y - normal[1], context.pos.z - normal[2]);
        let back_name = level.facts.get(level.block_state(back)).name.to_string();
        let extracting = back_name == BASIN_BLOCK || back_name == DEPOT_BLOCK || back_name == "create:belt";
        if let Some(s1) = level.native_state_with_property(state, "facing", facing) {
            let s2 = if extracting { level.native_state_with_property(s1, "unloading", "true") } else { Some(s1) };
            // sideways above a belt: a belt funnel, working on the belt below
            let below = BlockPos::new(context.pos.x, context.pos.y - 1, context.pos.z);
            let below_name = level.facts.get(level.block_state(below)).name.to_string();
            let s3 = match s2 {
                Some(st) if normal[1] == 0 && below_name == "create:belt" => level.native_state_with_property(st, "on_belt", "true"),
                other => other,
            };
            if let Some(s) = s3 {
                *answer = Some(Some(s));
            }
        }
        return;
    }
    if is_chute_name(&name) {
        chute_placement(level, state, context, &name, answer);
        return;
    }
    if name == "create:mechanical_harvester" {
        harvester_placement(level, state, context, answer);
        return;
    }
    if name.starts_with("create:") && is_sail(&name) && !name.ends_with("_wool") {
        // SailBlock.getStateForPlacement: facing is the opposite of the way the player looks (the nearest of the six
        // directions), wherever it is put; the side clicked does not matter. Against another sail or frame the
        // placement helper copies that one's facing instead.
        let normal = context.face.normal();
        let mut facing = neg(nearest_looking(context.yaw, context.pitch));
        if !context.sneaking {
            let back = BlockPos::new(context.pos.x - normal[0], context.pos.y - normal[1], context.pos.z - normal[2]);
            let st = level.block_state(back);
            if is_sail(&level.facts.get(st).name.to_string()) {
                if let Some(f) = level.registry.state(st).and_then(|s| s.properties.get("facing")).and_then(|v| parse_dir(v)) {
                    // the helper only continues a sail sideways, not out of its front or back
                    if axis_of(f) != axis_of(normal) {
                        facing = f;
                    }
                }
            }
        }
        *answer = Some(level.native_state_with_property(state, "facing", dir_name(facing)));
        return;
    }
    let Some(kind) = kind_of(&name) else { return };
    if kind == Kind::Mixer {
        return;
    }
    let at = context.pos;
    let look = nearest_looking(context.yaw, context.pitch);
    let mut feeding: Vec<[i32; 3]> = Vec::new();
    if !context.sneaking {
        for a in 0..3 {
            for s in [-1, 1] {
                let mut d = [0; 3];
                d[a] = s;
                let nb = BlockPos::new(at.x + d[0], at.y + d[1], at.z + d[2]);
                if let Some(n) = node_from_state(level, level.block_state(nb)) {
                    if n.has_end(neg(d)) {
                        feeding.push(d);
                    }
                }
            }
        }
    }
    let new = if kind == Kind::Gearbox {
        // A gearbox has ports on the four sides across its axis. The plain one lies flat (axis y);
        // the vertical one (ports above and below) takes the horizontal axis you look along.
        let vertical = name == "create:vertical_gearbox";
        let mut axis = if vertical {
            let a = axis_of(look);
            if a == 1 { 0 } else { a }
        } else {
            1
        };
        if let Some(d) = feeding.first() {
            let fa = axis_of(*d);
            if vertical && fa == axis {
                axis = if fa == 0 { 2 } else { 0 };
            }
        }
        level.native_state_with_property(state, "axis", axis_char(axis))
    } else if kind == Kind::Valve {
        // The pipe runs along the axis you look along; the shaft goes across it, towards a shaft beside the valve.
        // Against a pipe, tank or pump it lines up with it (the clicked face decides the axis); beside one it
        // takes that axis; with nothing to join it follows the axis of the face you clicked, then your look.
        let normal = context.face.normal();
        let mut pipe = if normal == [0, 0, 0] { axis_of(look) } else { axis_of(normal) };
        if feeding.is_empty() && !context.sneaking {
            let is_fluid = |n: &str| matches!(n, PIPE | TANK | GLASS | SPOUT | DRAIN | PUMP | VALVE | BASIN_BLOCK);
            let back = BlockPos::new(at.x - normal[0], at.y - normal[1], at.z - normal[2]);
            let back_name = level.facts.get(level.block_state(back)).name.to_string();
            if is_fluid(back_name.as_str()) {
                pipe = axis_of(normal);
            } else {
                let mut found: Option<usize> = None;
                for a in 0..3 {
                    for s in [-1, 1] {
                        let nb = BlockPos::new(at.x + if a == 0 { s } else { 0 }, at.y + if a == 1 { s } else { 0 }, at.z + if a == 2 { s } else { 0 });
                        let nn = level.facts.get(level.block_state(nb)).name.to_string();
                        if found.is_none() && is_fluid(nn.as_str()) {
                            found = Some(a);
                        }
                    }
                }
                if let Some(a) = found {
                    pipe = a;
                }
            }
        }
        let turn: Option<usize> = feeding.first().map(|d| axis_of(*d));
        if let Some(r) = turn {
            if pipe == r {
                pipe = if r == 0 { 2 } else { 0 };
            }
        }
        let first = match turn {
            Some(r) => valve_axis(pipe, true) == r,
            None => true,
        };
        let mut dirv = [0; 3];
        dirv[pipe] = if look[pipe] != 0 { look[pipe] } else { 1 };
        level
            .native_state_with_property(state, "facing", dir_name(dirv))
            .and_then(|s| level.native_state_with_property(s, "axis_along_first", if first { "true" } else { "false" }))
            .and_then(|s| level.native_state_with_property(s, "enabled", "true"))
    } else if matches!(kind, Kind::Deployer | Kind::Piston) {
        // DirectionalAxisKineticBlock: faces away from the player (towards them when sneaking); the shaft runs
        // across it, towards a shaft beside the block when there is one.
        // as in Create: towards the player, away from them when sneaking
        let mut facing = neg(look);
        if context.sneaking {
            facing = look;
        }
        if kind == Kind::Piston {
            // a piston pushes the way the player looks
            facing = neg(facing);
        }
        let first;
        if axis_of(facing) != 1 {
            let mut along = axis_of(facing) == 2;
            if feeding.iter().any(|d| d[1] != 0) {
                along = axis_of(facing) == 0;
            }
            first = along;
        } else {
            let mut preferred: Option<[i32; 3]> = None;
            let mut clash = false;
            for d in feeding.iter().filter(|d| d[1] == 0) {
                match preferred {
                    Some(p) if axis_of(p) != axis_of(*d) => clash = true,
                    _ => preferred = Some(*d),
                }
            }
            first = match preferred {
                Some(p) if !clash => axis_of(p) == 0,
                _ => axis_of(nearest_looking(context.yaw, 0.0)) == 0,
            };
        }
        let with_facing = level.native_state_with_property(state, "facing", dir_name(facing));
        with_facing.and_then(|s| level.native_state_with_property(s, "axis_along_first", if first { "true" } else { "false" }))
    } else if kind == Kind::Saw {
        let mut facing = neg(look);
        if context.sneaking {
            facing = look;
        }
        let f = axis_of(facing);
        let mut across = (0..3).filter(|a| *a != f);
        let low = across.next().unwrap_or(0);
        let mut first = false;
        if let Some(d) = feeding.first() {
            if f != 1 && d[1] == 0 {
                facing = neg(*d);
            } else {
                first = axis_of(*d) == low;
            }
        }
        let with_facing = level.native_state_with_property(state, "facing", dir_name(facing));
        with_facing.and_then(|s| level.native_state_with_property(s, "axis_along_first", if first { "true" } else { "false" }))
    } else if kind == Kind::Crafter {
        let mut facing = neg(nearest_looking(context.yaw, 0.0));
        if let Some(d) = feeding.first() {
            if d[1] == 0 {
                facing = neg(*d);
            }
        }
        let right = right_vec(facing);
        let mut pointing = "up";
        for d in [[0, 1, 0], [0, -1, 0], right, neg(right)] {
            let nb = BlockPos::new(at.x + d[0], at.y + d[1], at.z + d[2]);
            let st = level.block_state(nb);
            if level.facts.get(st).name.to_string() != "create:mechanical_crafter" {
                continue;
            }
            let Some(props) = level.registry.state(st).map(|s| &s.properties) else { continue };
            if props.get("facing").and_then(|v| parse_dir(v)) == Some(facing) {
                if let Some(p) = props.get("pointing") {
                    pointing = POINTS.iter().copied().find(|x| *x == p.as_str()).unwrap_or("up");
                    break;
                }
            }
        }
        let with_facing = level.native_state_with_property(state, "facing", dir_name(facing));
        with_facing.and_then(|s| level.native_state_with_property(s, "pointing", pointing))
    } else if kind == Kind::Hose {
        // Horizontal; its shaft side (clockwise of the facing) turns towards a shaft end beside it.
        let mut f = [look[0], 0, look[2]];
        if f == [0, 0, 0] {
            f = [0, 0, 1];
        }
        if let Some(d) = feeding.iter().find(|d| d[1] == 0) {
            f = [d[2], 0, -d[0]];
        }
        let placed = level.native_state_with_property(state, "facing", dir_name(f));
        let in_water = level.facts.get(level.block_state(at)).name.to_string() == "minecraft:water";
        placed.map(|st| if in_water { level.native_state_with_property(st, "waterlogged", "true").unwrap_or(st) } else { st })
    } else if kind.uses_facing() {
        // Directions where the neighbour can take a shaft end.
        let mut facing = match kind {
            Kind::Motor => neg(look),
            Kind::Crank | Kind::Handle => neg(look),
            Kind::Psi => neg(look),
            Kind::Bearing | Kind::Windmill => neg(look),
            Kind::Drill => look,
            Kind::Fan => {
                if context.sneaking {
                    look
                } else {
                    neg(look)
                }
            }
            Kind::Press => {
                let mut h = look;
                if h[1] != 0 {
                    h = [0, 0, 1];
                }
                h
            }
            _ => look,
        };
        if let Some(d) = feeding.first() {
            facing = match kind {
                Kind::Motor => *d,
                Kind::Crank | Kind::Drill | Kind::Handle | Kind::Fan | Kind::Bearing | Kind::Windmill | Kind::Arm => neg(*d),
                _ => facing,
            };
        }
        if kind == Kind::Wheel || kind == Kind::LargeWheel {
            facing = look;
        }
        if kind == Kind::Pump && !context.sneaking {
            // turn on the axis of a cogwheel beside it, as the pump meshes like a small cog
            'seek: for a in 0..3 {
                for s in [-1, 1] {
                    let mut d = [0; 3];
                    d[a] = s;
                    let nb = BlockPos::new(at.x + d[0], at.y + d[1], at.z + d[2]);
                    if let Some(n) = node_from_state(level, level.block_state(nb)) {
                        if n.is_cog() && n.axis != a {
                            let mut f = [0; 3];
                            f[n.axis] = if look[n.axis] != 0 { look[n.axis] } else { 1 };
                            facing = f;
                            break 'seek;
                        }
                    }
                }
            }
        }
        level.native_state_with_property(state, "facing", dir_name(facing))
    } else {
        let mut axes: Vec<usize> = feeding.iter().map(|d| axis_of(*d)).collect();
        axes.dedup();
        let mut axis = if axes.len() == 1 { axes[0] } else { axis_of(look) };
        if axes.is_empty() && !context.sneaking {
            let clicked = BlockPos::new(context.hit_pos.x, context.hit_pos.y, context.hit_pos.z);
            if let Some(n) = node_from_state(level, level.block_state(clicked)) {
                if n.is_cog() && matches!(kind, Kind::Cogwheel | Kind::LargeCogwheel) {
                    axis = n.axis;
                }
            }
        }
        let mut st = if kind == Kind::Sequenced {
            // HorizontalAxisKineticBlock with a vertical flag: a vertical gearshift keeps the horizontal axis you look along
            let (across, vertical) = if axis == 1 {
                (if nearest_looking(context.yaw, 0.0)[0] != 0 { 0 } else { 2 }, true)
            } else {
                (axis, false)
            };
            level
                .native_state_with_property(state, "axis", axis_char(across))
                .and_then(|s| level.native_state_with_property(s, "vertical", if vertical { "true" } else { "false" }))
        } else {
            level.native_state_with_property(state, "axis", axis_char(axis))
        };
        if matches!(kind, Kind::Chain | Kind::AdjChain) {
            if let Some(s1) = st {
                let first = chain_first_for(level, at, axis, axis_of(look));
                if let Some(s2) = level.native_state_with_property(s1, "axis_along_first", if first { "true" } else { "false" }) {
                    st = Some(s2);
                }
            }
        }
        st
    };
    if let Some(s) = new {
        *answer = Some(Some(s));
    }
}

// ---- the creative motors screen ----
// As on Java: "Generated Speed in RPM" over a long track with a handle that shows the speed. Press on
// the track and slide, let go to confirm; two buttons give the direction. The menu is a one-slot menu
// (data/create/horizon/menu/creative_motor.json, its slot hidden) whose three data slots are the
// speed and the stress of its network (asked for, available). A press on the track sets the speed at
// once (through the menu button, so it works for guests); sliding is followed by the screen and
// handed to the motor when the press ends (in a world of your own).

struct Btn {
    id: i32,
    label: &'static str,
    x: f32,
    y: f32,
    w: f32,
    h: f32,
}

const SLIDER_X: f32 = 46.0;
const SLIDER_Y: f32 = 24.0;
const SLIDER_W: f32 = 196.0;
const SLIDER_H: f32 = 48.0;

const BUTTONS: [Btn; 2] = [
    Btn { id: 20, label: "CW", x: 12.0, y: 38.0, w: 24.0, h: 14.0 },
    Btn { id: 21, label: "CCW", x: 12.0, y: 54.0, w: 24.0, h: 14.0 },
];

static DRAG: AtomicBool = AtomicBool::new(false);
static MOTOR_AT: Mutex<Option<[i32; 3]>> = Mutex::new(None);
static COMMIT: Mutex<Option<([i32; 3], i32)>> = Mutex::new(None);

// The speed under a pointer (GUI pixels from the screen top left): the further right, the faster;
// the upper half of the pad turns the other way (negative), the lower half turns forward.
fn rpm_at(x: f32, y: f32) -> i32 {
    let mag = ((x - SLIDER_X) / SLIDER_W * 256.0).round().clamp(0.0, 256.0) as i32;
    if y < SLIDER_Y + SLIDER_H / 2.0 {
        -mag
    } else {
        mag
    }
}

fn on_track(at: [f32; 2]) -> bool {
    at[0] >= SLIDER_X - 6.0 && at[0] <= SLIDER_X + SLIDER_W + 6.0 && at[1] >= SLIDER_Y - 3.0 && at[1] < SLIDER_Y + SLIDER_H + 3.0
}

// What a press at `at` (GUI pixels from the screen top left) does: a menu button id.
fn hit(at: [f32; 2]) -> Option<i32> {
    if on_track(at) {
        let v = rpm_at(at[0], at[1]);
        return Some(1000 + v.abs() * 2 + if v < 0 { 1 } else { 0 });
    }
    BUTTONS
        .iter()
        .find(|b| at[0] >= b.x && at[0] < b.x + b.w && at[1] >= b.y && at[1] < b.y + b.h)
        .map(|b| b.id)
}

fn local(screen: &NativeScreenView<'_>) -> [f32; 2] {
    [screen.mouse[0] - screen.rect[0], screen.mouse[1] - screen.rect[1]]
}

pub fn mouse_pressed(screen: &NativeScreenView<'_>, button: i32) {
    if button == 0 && amount_menu(screen.menu) {
        if amount_on_track(local(screen)) {
            AMT_DRAG.store(true, Ordering::Relaxed);
        }
        return;
    }
    if button != 0 || screen.menu != Some(MOTOR_MENU) {
        return;
    }
    if on_track(local(screen)) {
        DRAG.store(true, Ordering::Relaxed);
    }
}

pub fn mouse_released(screen: &NativeScreenView<'_>, button: i32) {
    if button == 0 && AMT_DRAG.swap(false, Ordering::Relaxed) {
        let at = AMT_AT.lock().ok().and_then(|g| *g);
        if let Some(key) = at {
            let (lo, hi) = amount_range(screen.menu);
            let value = amount_value_at(local(screen)[0], lo, hi);
            if let Ok(mut slot) = AMT_COMMIT.lock() {
                *slot = Some((key, value));
            }
        }
        return;
    }
    if button != 0 || !DRAG.swap(false, Ordering::Relaxed) {
        return;
    }
    let at = MOTOR_AT.lock().ok().and_then(|g| *g);
    if let Some(key) = at {
        let l = local(screen);
        let value = rpm_at(l[0], l[1]);
        if let Ok(mut slot) = COMMIT.lock() {
            *slot = Some((key, value));
        }
    }
}

// The menu of a brass funnel and a smart chute: how many items one go moves.
fn amount_block(block: &str) -> bool {
    block == "create:brass_funnel" || block == SMART_CHUTE || block == "create:brass_tunnel"
}

struct AmtBtn {
    id: i32,
    label: &'static str,
    x: f32,
    y: f32,
    w: f32,
    h: f32,
}

// The amount slider: a track with a handle, press on it and slide, let go to confirm. The fine
// handle lands where it is let go, with no snapping.
const AS_X: f32 = 16.0;
const AS_Y: f32 = 44.0;
const AS_W: f32 = 144.0;
const AS_H: f32 = 18.0;

const AMOUNT_BUTTONS: [AmtBtn; 0] = [];

static AMT_DRAG: AtomicBool = AtomicBool::new(false);
static AMT_AT: Mutex<Option<[i32; 3]>> = Mutex::new(None);
static AMT_COMMIT: Mutex<Option<([i32; 3], i32)>> = Mutex::new(None);

// The amount under a pointer (GUI pixels from the screen top left): 1 at the left end, 64 at the right.
fn amount_value_at(x: f32, lo: i32, hi: i32) -> i32 {
    (lo as f32 + (x - AS_X) / AS_W * (hi - lo) as f32).round().clamp(lo as f32, hi as f32) as i32
}

// The range of the slider of a menu: a brass tunnel picks one of its six modes, the rest an amount.
fn amount_range(menu: Option<&str>) -> (i32, i32) {
    if menu == Some("create:brass_tunnel") {
        (0, 5)
    } else {
        (1, 64)
    }
}

fn amount_on_track(at: [f32; 2]) -> bool {
    at[0] >= AS_X - 10.0 && at[0] <= AS_X + AS_W + 10.0 && at[1] >= AS_Y - 2.0 && at[1] < AS_Y + AS_H + 2.0
}

fn amount_menu(menu: Option<&str>) -> bool {
    menu == Some(SMART_CHUTE) || menu == Some("create:brass_funnel") || menu == Some("create:brass_tunnel")
}

fn amount_hit(at: [f32; 2], lo: i32, hi: i32) -> Option<i32> {
    if let Some(b) = AMOUNT_BUTTONS.iter().find(|b| at[0] >= b.x && at[0] < b.x + b.w && at[1] >= b.y && at[1] < b.y + b.h) {
        return Some(b.id);
    }
    if amount_on_track(at) {
        return Some(1000 + amount_value_at(at[0], lo, hi));
    }
    None
}

// A slide that ended: hand the final amount to the block on its next tick.
fn amount_commit(pos: [i32; 3], nbt: &mut Compound) -> bool {
    amount_commit_in(pos, nbt, "cnt", 1, 64)
}

fn amount_commit_in(pos: [i32; 3], nbt: &mut Compound, field: &str, lo: i32, hi: i32) -> bool {
    if let Ok(mut slot) = AMT_COMMIT.lock() {
        if let Some((key, value)) = *slot {
            if key == pos {
                put_int(nbt, field, value.clamp(lo, hi));
                *slot = None;
                return true;
            }
        }
    }
    false
}

fn amount_press(game: &mut Game<'_>, pos: [i32; 3], entity: &mut ModBlockEntity, id: i32) {
    if let Ok(mut at) = AMT_AT.lock() {
        *at = Some(pos);
    }
    let tunnel = entity.id == TUNNEL_BE;
    let (field, lo, hi) = if tunnel { ("mode", 0, 6) } else { ("cnt", 1, 64) };
    let cur = get_int(&entity.nbt, field, if tunnel { 0 } else { 16 });
    let next = match id {
        103 => cur - 1,
        104 => cur + 1,
        1000..=1064 => id - 1000,
        _ => return,
    }
    .clamp(lo, hi);
    put_int(&mut entity.nbt, field, next);
    if tunnel {
        let mv = get_int(&entity.nbt, "mv", 0) + 1;
        put_int(&mut entity.nbt, "mv", mv);
    }
    entity.data.clear();
    entity.data.push(next);
    game.native_block_entity_sync(pos);
}

fn amount_draw(game: &Game<'_>, block: &str, data: &[i32], batch: &mut HudBatch, origin: [f32; 2]) {
    let (ox, oy) = (origin[0], origin[1]);
    let cursor = game.native_cursor();
    let dragging = AMT_DRAG.load(Ordering::Relaxed);
    let tunnel = block == "create:brass_tunnel";
    let (lo, hi) = amount_range(Some(block));
    let set = data.first().copied().unwrap_or(if tunnel { 0 } else { 16 });
    let now = if dragging { amount_value_at(cursor[0] - ox, lo, hi) } else { set };
    game.native_fill(batch, [ox + 2.0, oy + 2.0, 172.0, 80.0], 0xFF1B100D);
    let title = if tunnel { "Brass Tunnel" } else if block == SMART_CHUTE { "Smart Chute" } else { "Brass Funnel" };
    centred(game, batch, title, ox + 88.0, oy + 7.0, 0xE9D3A0);
    centred(game, batch, if tunnel { "Distribution Mode" } else { "Extraction Stack Size" }, ox + 88.0, oy + 18.0, 0xCDBA8C);
    let shown = if tunnel { TUNNEL_MODES[now.clamp(0, 6) as usize].to_string() } else { now.to_string() };
    centred(game, batch, &shown, ox + 88.0, oy + 29.0, 0xFFF3E3B8);
    for b in AMOUNT_BUTTONS.iter() {
        let on = false;
        let over = amount_hit([cursor[0] - ox, cursor[1] - oy], lo, hi) == Some(b.id);
        let face = if on { 0xFFF3E3B8 } else if over { 0xFFD8BC83 } else { BEIGE };
        game.native_fill(batch, [ox + b.x, oy + b.y, b.w, b.h], GOLD_DARK);
        game.native_fill(batch, [ox + b.x + 1.0, oy + b.y + 1.0, b.w - 2.0, b.h - 2.0], face);
        let w = game.native_text_width(b.label);
        game.native_text(batch, b.label, [ox + b.x + (b.w - w) / 2.0, oy + b.y + 3.0], 0x3A2412, false);
    }
    // the track: a gold frame, the filled part up to the handle, ticks every 8
    let thumb = ox + AS_X + (now - lo) as f32 / (hi - lo) as f32 * AS_W;
    game.native_fill(batch, [ox + AS_X - 3.0, oy + AS_Y - 3.0, AS_W + 6.0, AS_H + 6.0], GOLD);
    game.native_fill(batch, [ox + AS_X - 1.0, oy + AS_Y - 1.0, AS_W + 2.0, AS_H + 2.0], MAROON);
    game.native_fill(batch, [ox + AS_X, oy + AS_Y + AS_H - 5.0, (thumb - (ox + AS_X)).max(0.0), 4.0], GOLD_DARK);
    let ticks: Vec<i32> = if tunnel { (0..=5).collect() } else { vec![1, 8, 16, 24, 32, 40, 48, 56, 64] };
    for v in ticks {
        let x = ox + AS_X + (v - lo) as f32 / (hi - lo) as f32 * AS_W;
        game.native_fill(batch, [x - 0.5, oy + AS_Y + 1.0, 1.0, 3.0], 0xFF4A2A22);
    }
    // the handle with the amount on it
    game.native_fill(batch, [thumb - 11.0, oy + AS_Y + 2.0, 22.0, 14.0], GOLD_DARK);
    game.native_fill(batch, [thumb - 10.0, oy + AS_Y + 3.0, 20.0, 12.0], if dragging { 0xFFF3E3B8 } else { BEIGE });
    let label = if tunnel { (now + 1).to_string() } else { now.to_string() };
    let w = game.native_text_width(&label);
    game.native_text(batch, &label, [thumb - w / 2.0, oy + AS_Y + 5.0], 0x3A2412, false);
    let hint = if tunnel { "Slide to pick the mode. Let go to confirm" } else { "Click the box with an item to set the filter" };
    centred(game, batch, hint, ox + 88.0, oy + 78.0, 0xA89C78);
}


// ---- the engine container bridge ----
// Basins and depots keep their items in the block entity text, but other mods (and the engine's hoppers)
// only see the container slots. These slots mirror the lists: what someone puts into or takes out of a slot
// since the last tick is moved into or out of the list, then the slots are written again from the list.

fn mirror_read(n: &Compound, key: &str, len: usize) -> Vec<Option<(String, u32)>> {
    let text = get_text(n, key);
    let mut out: Vec<Option<(String, u32)>> = text
        .split(';')
        .map(|p| {
            let mut f = p.splitn(2, '|');
            match (f.next(), f.next()) {
                (Some(i), Some(c)) if !i.is_empty() => c.parse::<u32>().ok().map(|c| (i.to_string(), c)),
                _ => None,
            }
        })
        .collect();
    out.resize(len, None);
    out
}

fn mirror_write(n: &mut Compound, key: &str, v: &[Option<(String, u32)>]) {
    let parts: Vec<String> = v
        .iter()
        .map(|x| match x {
            Some((i, c)) => i.clone() + "|" + &c.to_string(),
            None => String::new(),
        })
        .collect();
    n.insert(JavaString::from(key), Tag::String(JavaString::from(parts.join(";").as_str())));
}

// Mirrors `list` in the slots base..base+len of the entity. `cap` is how many stacks the list may hold.
fn mirror_sync(e: &mut ModBlockEntity, key: &str, base: usize, len: usize, list: &mut Vec<(String, u32)>, cap: usize) {
    if e.items.len() < base + len {
        e.items.resize(base + len, None);
    }
    let prev = mirror_read(&e.nbt, key, len);
    for i in 0..len {
        let cur = e.items[base + i].as_ref().map(|s| (s.item.to_string(), s.count));
        if cur == prev[i] {
            continue;
        }
        match (&prev[i], &cur) {
            (Some((pi, pc)), Some((ci, cc))) if pi == ci => {
                if cc > pc {
                    stacks_add(list, ci, cc - pc, cap);
                } else {
                    bag_take(list, pi, pc - cc);
                }
            }
            (p, c) => {
                if let Some((pi, pc)) = p {
                    bag_take(list, pi, *pc);
                }
                if let Some((ci, cc)) = c {
                    stacks_add(list, ci, *cc, cap);
                }
            }
        }
    }
    let mut now: Vec<Option<(String, u32)>> = vec![None; len];
    for i in 0..len {
        if let Some(st) = list.get(i) {
            now[i] = Some(st.clone());
        }
        e.items[base + i] = now[i].as_ref().map(|(it, c)| stack_of(it, *c));
    }
    mirror_write(&mut e.nbt, key, &now);
}

fn basin_bridge(e: &mut ModBlockEntity) {
    let mut inb = bag_read(&e.nbt, "in");
    let mut out = bag_read(&e.nbt, "out");
    mirror_sync(e, "mi", 0, BASIN_SLOTS, &mut inb, BASIN_SLOTS);
    mirror_sync(e, "mo", BASIN_SLOTS, BASIN_SLOTS, &mut out, BASIN_SLOTS);
    bag_write(&mut e.nbt, "in", &inb);
    bag_write(&mut e.nbt, "out", &out);
}

fn depot_bridge(e: &mut ModBlockEntity) {
    let mut list = depot_list(&e.nbt);
    mirror_sync(e, "md", 0, DEPOT_SLOTS, &mut list, DEPOT_SLOTS);
    depot_store(&mut e.nbt, &list);
}

pub fn container(block: &str, container: &mut Option<ModContainer>) {
    if block == ARM_BLOCK {
        *container = Some(ModContainer { slots: 1, ..Default::default() });
        return;
    }
    if block == BASIN_BLOCK {
        let all: Vec<usize> = (0..BASIN_SLOTS * 2).collect();
        *container = Some(ModContainer {
            slots: BASIN_SLOTS * 2,
            faces: [all.clone(), all.clone(), all.clone(), all.clone(), all.clone(), all.clone()],
            inputs: (0..BASIN_SLOTS).collect(),
            // BasinBlockEntity: one handler for every side, the same as inputs and output together; items go
            // into the input slots only, and come out of any slot
            outputs: (0..BASIN_SLOTS * 2).collect(),
            menu: None,
        });
        return;
    }
    if block == DEPOT_BLOCK {
        let all: Vec<usize> = (0..DEPOT_SLOTS).collect();
        *container = Some(ModContainer {
            slots: DEPOT_SLOTS,
            faces: [all.clone(), all.clone(), all.clone(), all.clone(), all.clone(), all.clone()],
            inputs: all.clone(),
            outputs: all,
            menu: None,
        });
        return;
    }
    if amount_block(block) {
        *container = Some(ModContainer { slots: 1, menu: Some(block.to_string()), ..Default::default() });
        return;
    }
    if block == PSI_BLOCK {
        let all: Vec<usize> = (0..PSI_SLOTS).collect();
        *container = Some(ModContainer {
            slots: PSI_SLOTS,
            faces: [all.clone(), all.clone(), all.clone(), all.clone(), all.clone(), all.clone()],
            inputs: all.clone(),
            outputs: all,
            menu: None,
        });
        return;
    }
    if block == SEQ_BLOCK {
        *container = Some(ModContainer { slots: 1, menu: Some(SEQ_MENU.to_string()), ..Default::default() });
        return;
    }
    if block == MOTOR_BLOCK {
        *container = Some(ModContainer {
            slots: 1,
            menu: Some(MOTOR_MENU.to_string()),
            ..Default::default()
        });
    }
}

pub fn screen(block: &str, screen: &mut Option<NativeScreen>) {
    if amount_block(block) {
        *screen = Some(NativeScreen {
            width: 176.0,
            height: 88.0,
            slots: vec![None],
            inventory_y: 4000.0,
            inventory_x: 0.0,
            own_labels: true,
        });
        return;
    }
    if block == SEQ_BLOCK {
        *screen = Some(NativeScreen {
            width: SEQ_W,
            height: SEQ_H,
            slots: vec![None],
            inventory_y: 4000.0,
            inventory_x: 0.0,
            own_labels: true,
        });
        return;
    }
    if block == MOTOR_BLOCK {
        *screen = Some(NativeScreen {
            width: 256.0,
            height: 96.0,
            slots: vec![None],
            inventory_y: 4000.0,
            inventory_x: 0.0,
            own_labels: true,
        });
    }
}

const GOLD: u32 = 0xFFC9984F;
const GOLD_DARK: u32 = 0xFF7A5427;
const BEIGE: u32 = 0xFFE9D3A0;
const MAROON: u32 = 0xFF2A1210;

fn centred(game: &Game<'_>, batch: &mut HudBatch, text: &str, centre: f32, y: f32, color: u32) {
    let width = game.native_text_width(text);
    game.native_text(batch, text, [centre - width / 2.0, y], color, false);
}

pub fn screen_draw(game: &Game<'_>, block: &str, data: &[i32], batch: &mut HudBatch, origin: [f32; 2]) {
    if amount_block(block) {
        amount_draw(game, block, data, batch, origin);
        return;
    }
    if block == SEQ_BLOCK {
        seq_draw(game, data, batch, origin);
        return;
    }
    if block != MOTOR_BLOCK {
        return;
    }
    let setting = data.first().copied().unwrap_or(MOTOR_DEFAULT_RPM);
    let load = data.get(1).copied().unwrap_or(0);
    let cap = data.get(2).copied().unwrap_or(0);
    let cursor = game.native_cursor();
    let dragging = DRAG.load(Ordering::Relaxed);
    let rpm = if dragging { rpm_at(cursor[0] - origin[0], cursor[1] - origin[1]) } else { setting };
    let (ox, oy) = (origin[0], origin[1]);
    // the dark board the controls sit on
    game.native_fill(batch, [ox + 2.0, oy + 2.0, 252.0, 92.0], 0xFF1B100D);
    centred(game, batch, "Generated Speed in RPM", ox + 128.0, oy + 10.0, 0xE9D3A0);
    // the direction buttons
    game.native_fill(batch, [ox + 10.0, oy + 36.0, 28.0, 34.0], GOLD);
    for b in BUTTONS.iter() {
        let on = (b.id == 20 && rpm >= 0) || (b.id == 21 && rpm < 0);
        let over = hit([cursor[0] - ox, cursor[1] - oy]) == Some(b.id);
        let face = if on { 0xFFF3E3B8 } else if over { 0xFFD8BC83 } else { BEIGE };
        game.native_fill(batch, [ox + b.x, oy + b.y, b.w, b.h], GOLD_DARK);
        game.native_fill(batch, [ox + b.x + 1.0, oy + b.y + 1.0, b.w - 2.0, b.h - 2.0], face);
        let w = game.native_text_width(b.label);
        game.native_text(batch, b.label, [ox + b.x + (b.w - w) / 2.0, oy + b.y + 3.0], 0x3A2412, false);
    }
    // the pad: two lanes, the upper one negative (counter clockwise), the lower one positive;
    // ticks every 32 rpm
    game.native_fill(batch, [ox + SLIDER_X - 3.0, oy + SLIDER_Y - 3.0, SLIDER_W + 6.0, SLIDER_H + 6.0], GOLD);
    game.native_fill(batch, [ox + SLIDER_X - 1.0, oy + SLIDER_Y - 1.0, SLIDER_W + 2.0, SLIDER_H + 2.0], MAROON);
    game.native_fill(batch, [ox + SLIDER_X, oy + SLIDER_Y + SLIDER_H / 2.0 - 0.5, SLIDER_W, 1.0], 0xFF4A2A22);
    for i in 0..=8 {
        let x = ox + SLIDER_X + i as f32 * SLIDER_W / 8.0;
        let tick = if i == 0 { 0xFF8A5A3A } else { 0xFF4A2A22 };
        game.native_fill(batch, [x - 0.5, oy + SLIDER_Y + 1.0, 1.0, 4.0], tick);
        game.native_fill(batch, [x - 0.5, oy + SLIDER_Y + SLIDER_H - 5.0, 1.0, 4.0], tick);
    }
    game.native_text(batch, "- (up)", [ox + SLIDER_X + 3.0, oy + SLIDER_Y + 6.0], 0x8A6A52, false);
    game.native_text(batch, "+ (down)", [ox + SLIDER_X + 3.0, oy + SLIDER_Y + SLIDER_H - 14.0], 0x8A6A52, false);
    // the handle with the speed on it: right = faster, up = negative
    let value = rpm.clamp(-MOTOR_MAX_RPM, MOTOR_MAX_RPM);
    let thumb = ox + SLIDER_X + value.abs() as f32 / 256.0 * SLIDER_W;
    let lane = if value < 0 { oy + SLIDER_Y + 3.0 } else { oy + SLIDER_Y + SLIDER_H / 2.0 + 3.0 };
    game.native_fill(batch, [thumb - 19.0, lane, 38.0, 18.0], GOLD_DARK);
    game.native_fill(batch, [thumb - 18.0, lane + 1.0, 36.0, 16.0], BEIGE);
    let label = value.to_string();
    let w = game.native_text_width(&label);
    game.native_text(batch, &label, [thumb - w / 2.0, lane + 5.0], 0x3A2412, false);
    centred(game, batch, "Slide right = faster, up = reverse. Let go to confirm", ox + 128.0, oy + 76.0, 0xCDBA8C);
    let stress = "Stress: ".to_string() + &load.to_string() + " / " + &cap.to_string() + " SU";
    let color = if load > cap { 0xE05050 } else { 0xA89C78 };
    centred(game, batch, &stress, ox + 128.0, oy + 85.0, color);
}

pub fn screen_click(block: &str, at: [f32; 2], button: &mut Option<i32>) {
    if block == SEQ_BLOCK {
        if let Some(id) = seq_hit(at) {
            *button = Some(id);
        }
        return;
    }
    if amount_block(block) {
        let (lo, hi) = amount_range(Some(block));
        if let Some(id) = amount_hit(at, lo, hi) {
            *button = Some(id);
        }
        return;
    }
    if block == MOTOR_BLOCK {
        if let Some(id) = hit(at) {
            *button = Some(id);
        }
    }
}

pub fn menu_button(game: &mut Game<'_>, pos: [i32; 3], entity: &mut ModBlockEntity, id: i32) {
    if entity.id == BE_ID && game.native_block(pos) == SEQ_BLOCK {
        seq_press(&mut entity.nbt, id);
        return;
    }
    if (entity.id == FUNNEL_BE || entity.id == CHUTE_BE || entity.id == TUNNEL_BE) && amount_block(&game.native_block(pos)) {
        amount_press(game, pos, entity, id);
        return;
    }
    if entity.id != BE_ID || game.native_block(pos) != MOTOR_BLOCK {
        return;
    }
    let cur = motor_rpm(&entity.nbt);
    let next = match id {
        n if n >= 1000 => {
            let v = n - 1000;
            if v & 1 == 1 {
                -(v >> 1)
            } else {
                v >> 1
            }
        }
        20 => cur.abs(),
        21 => -cur.abs(),
        1 => cur - 64,
        2 => cur - 16,
        3 => cur - 1,
        4 => cur + 1,
        5 => cur + 16,
        6 => cur + 64,
        10 => -cur,
        11 => 0,
        12 => MOTOR_MAX_RPM,
        _ => return,
    };
    let next = next.clamp(-MOTOR_MAX_RPM, MOTOR_MAX_RPM);
    put_int(&mut entity.nbt, "rpm", next);
}

// ---- the encased fan: an air current in front of it (or behind, when it pulls) that pushes the items in
// it along and, past a catalyst, processes them ----
// Processing kinds: 1 splashing (water), 2 blasting (lava, a kindled burner), 3 smoking (fire, a campfire, a
// burner), 4 haunting (soul fire, a soul campfire).

const FAN_DISTANCE: f32 = 20.0;
const FAN_ARGMAX: f32 = 256.0;
const FAN_CHECK: i64 = 30;
const FAN_TIME: i32 = 150;

#[derive(Clone)]
struct FanCurrent {
    facing: [i32; 3],
    pushing: bool,
    reach: f32,
    types: Vec<u8>,
    built: i64,
}

static FAN_CURRENTS: Mutex<Option<std::collections::HashMap<[i32; 3], FanCurrent>>> = Mutex::new(None);
static FAN_ITEMS: Mutex<Option<std::collections::HashMap<u32, (u8, i32)>>> = Mutex::new(None);
static FAN_DEPOTS: Mutex<Option<std::collections::HashMap<[i32; 3], (u8, i32)>>> = Mutex::new(None);

// The processing `offset` blocks out from the fans face (AirCurrent.getTypeAt).
fn fan_type_at(cur: &FanCurrent, offset: f32) -> u8 {
    if offset < 0.0 || offset > cur.reach {
        return 0;
    }
    let block = if cur.pushing { offset.floor() as usize + 1 } else { (offset.ceil() as usize).max(1) };
    let i = block.min(cur.types.len()).saturating_sub(1);
    cur.types.get(i).copied().unwrap_or(0)
}

// Whether air goes through the block at `p`: a block without a full collision box, or one in the
// create:fan_transparent tag (bars, grates, fences, leaves, campfires, burners, sail frames, copycat base).
fn fan_passes(game: &Game<'_>, p: [i32; 3]) -> bool {
    let state = game.world.block(p[0], p[1], p[2]);
    let f = game.res.facts().get(state);
    if !f.full_collision {
        return true;
    }
    let name: &str = &f.name;
    if name.ends_with("_bars") || name.contains("copper_grate") || name.ends_with("_fence") || name.ends_with("_leaves") {
        return true;
    }
    if name.ends_with("campfire") || name == "minecraft:mangrove_roots" {
        return true;
    }
    matches!(
        name,
        "create:blaze_burner"
            | "create:lit_blaze_burner"
            | "create:sail_frame"
            | "create:copycat_base"
            | "create:shaft"
            | "create:cogwheel"
            | "create:large_cogwheel"
            | "create:depot"
            | "create:belt"
            | "create:andesite_funnel"
            | "create:brass_funnel"
            | "create:hand_crank"
            | "create:fluid_pipe"
            | "create:glass_fluid_pipe"
            | "create:mechanical_pump"
            | "create:chute"
            | "create:smart_chute"
            | "create:basin"
    )
}

// What the block at `p` makes of the air that passes it (FanProcessingType.getAt): the type with the
// highest priority that is valid there (haunting 300 over smoking 200 over blasting 100; splashing 400
// is the highest of all).
fn fan_catalyst(game: &mut Game<'_>, p: [i32; 3]) -> u8 {
    let state = game.world.block(p[0], p[1], p[2]);
    let (name, logged) = {
        let f = game.res.facts().get(state);
        (f.name.to_string(), f.waterlogged)
    };
    if name == "minecraft:water" || logged {
        return 1;
    }
    if name == "minecraft:lava" {
        return 2;
    }
    let lit = game.native_block_property(p, "lit").map(|v| v == "true").unwrap_or(true);
    match name.as_str() {
        "minecraft:soul_fire" => 4,
        "minecraft:soul_campfire" => {
            if lit {
                4
            } else {
                0
            }
        }
        "minecraft:fire" => 3,
        "minecraft:campfire" => {
            if lit {
                3
            } else {
                0
            }
        }
        // heat at least fading blasts, smouldering (no fuel) smokes
        BURNER_BLOCK => {
            let fuel = game.native_with_mod_block_entity(p, |e| get_int(&e.nbt, "fuel", 0)).unwrap_or(0);
            if fuel > 0 {
                2
            } else {
                3
            }
        }
        _ => 0,
    }
}

// AirCurrent.rebuild: how far the air reaches (up to the first block that stops it) and what each block
// of it does, each block taking the processing of the last catalyst the air passed.
fn fan_build(game: &mut Game<'_>, pos: [i32; 3], facing: [i32; 3], about: f32) -> FanCurrent {
    let pushing = about > 0.0;
    let factor = (about.abs() / FAN_ARGMAX).min(1.0);
    let max = 3.0 + (FAN_DISTANCE - 3.0) * factor;
    let mut reach = max;
    for i in 0..(max.ceil() as i32) {
        let at = [pos[0] + facing[0] * (i + 1), pos[1] + facing[1] * (i + 1), pos[2] + facing[2] * (i + 1)];
        if !fan_passes(game, at) {
            reach = (i as f32).min(max);
            break;
        }
    }
    let limit = reach.ceil() as usize;
    let mut types = vec![0u8; limit];
    let mut kind = 0u8;
    let order: Vec<usize> = if pushing { (1..=limit).collect() } else { (1..=limit).rev().collect() };
    for i in order {
        let n = i as i32;
        let at = [pos[0] + facing[0] * n, pos[1] + facing[1] * n, pos[2] + facing[2] * n];
        let found = fan_catalyst(game, at);
        if found != 0 {
            kind = found;
        }
        types[i - 1] = kind;
    }
    FanCurrent { facing, pushing, reach, types, built: game.ticks as i64 }
}

fn fan_lookup(pos: [i32; 3]) -> Option<FanCurrent> {
    let g = FAN_CURRENTS.lock().ok()?;
    g.as_ref()?.get(&pos).cloned()
}

fn fan_store(pos: [i32; 3], cur: Option<FanCurrent>) {
    if let Ok(mut g) = FAN_CURRENTS.lock() {
        let map = g.get_or_insert_with(std::collections::HashMap::new);
        match cur {
            Some(c) => {
                map.insert(pos, c);
            }
            None => {
                map.remove(&pos);
            }
        }
    }
}

// Concrete powder turns to concrete in a splashing fan (Create generates these); every other splashing
// and haunting recipe comes from the pack recipe files, which are the originals from Create.
fn fan_builtin(kind: &str, item: &str) -> Option<Rec> {
    if kind != "create:splashing" {
        return None;
    }
    let name = item.strip_prefix("minecraft:")?;
    let colour = name.strip_suffix("_concrete_powder")?;
    Some(Rec { time: 1, outs: vec![(String::from("minecraft:") + colour + "_concrete", 1, 1.0)] })
}

fn cooked_stack(game: &Game<'_>, kind: &str, stack: &ItemStack) -> Option<ItemStack> {
    let c = game.recipes().cook(kind, stack)?;
    let mut out = c.result.clone();
    out.count *= stack.count;
    Some(out)
}

fn pack_stacks(list: Vec<(String, u32)>) -> Vec<ItemStack> {
    let mut out = Vec::new();
    for (item, count) in list {
        let mut left = count;
        while left > 0 {
            let n = left.min(64);
            out.push(stack_of(&item, n));
            left -= n;
        }
    }
    out
}

// What kind `kind` makes of `stack` (FanProcessingType.process): None when it does nothing to it, an empty
// list when it burns it away (food in a blast).
fn fan_results(game: &Game<'_>, seed: [i32; 3], kind: u8, stack: &ItemStack) -> Option<Vec<ItemStack>> {
    let item = stack.item.to_string();
    match kind {
        1 | 4 => {
            let which = if kind == 1 { "create:splashing" } else { "create:haunting" };
            let rec = custom_rec(game, which, &item).or_else(|| fan_builtin(which, &item))?;
            Some(pack_stacks(roll_outputs(game, seed, &rec, stack.count)))
        }
        3 => cooked_stack(game, "smoking", stack).map(|s| vec![s]),
        2 => {
            let Some(smelted) = cooked_stack(game, "smelting", stack).or_else(|| cooked_stack(game, "blasting", stack)) else {
                let fireproof = item.contains("netherite") || item == "minecraft:ancient_debris" || item == "minecraft:nether_star";
                return if fireproof { None } else { Some(Vec::new()) };
            };
            let smoked = cooked_stack(game, "smoking", stack);
            if smoked.map_or(false, |s| s.item == smelted.item) {
                return Some(Vec::new());
            }
            Some(vec![smelted])
        }
        _ => None,
    }
}

// The time an item has left in a processing: a new kind starts the time again. 0 or less means done; -2
// means there is nothing to make of it.
fn fan_countdown(old: Option<(u8, i32)>, kind: u8, count: u32, extra: i32) -> i32 {
    match old {
        Some((k, t)) if k == kind => t - 1,
        _ => FAN_TIME * ((count as i32 - 1).max(0) / 16 + 1) + extra,
    }
}

// FanProcessing.applyProcessing for a dropped item.
fn fan_item(game: &mut Game<'_>, id: u32, kind: u8) {
    let Some((stack, at, motion)) = game
        .dropped
        .iter()
        .find(|d| d.id == id)
        .map(|d| (d.stack.clone(), [d.position.x, d.position.y, d.position.z], [d.velocity.x, d.velocity.y, d.velocity.z]))
    else {
        return;
    };
    fan_process_particles(game, kind, at);
    let old = FAN_ITEMS.lock().ok().and_then(|g| g.as_ref().and_then(|m| m.get(&id).copied()));
    let left = fan_countdown(old, kind, stack.count, 0);
    if left == -2 {
        return;
    }
    let remember = |v: Option<(u8, i32)>| {
        if let Ok(mut g) = FAN_ITEMS.lock() {
            let map = g.get_or_insert_with(std::collections::HashMap::new);
            if map.len() > 512 {
                map.clear();
            }
            match v {
                Some(e) => {
                    map.insert(id, e);
                }
                None => {
                    map.remove(&id);
                }
            }
        }
    };
    if left > 0 {
        remember(Some((kind, left)));
        return;
    }
    let Some(results) = fan_results(game, [id as i32, 0, 0], kind, &stack) else {
        remember(Some((kind, -1)));
        return;
    };
    remember(None);
    // The item entity is removed (the way every other machine here takes one: count 0) and what came out is
    // dropped in its place. Only the count of an entity is ever changed through native_set_item_entity, so
    // turning one stack into another kind of item that way made the item just vanish.
    let dim = game.dim.id().to_string();
    let mut gone = stack;
    gone.count = 0;
    if !game.native_set_item_entity(&dim, id, gone) {
        // not taken: try again next tick rather than make a second copy
        remember(Some((kind, 1)));
        return;
    }
    let lift = [motion[0], motion[1].max(0.1), motion[2]];
    for out in results {
        game.spawn_item(out, at, lift, 10);
    }
}

// The same on what lies on a depot.
fn fan_depot(game: &mut Game<'_>, depot: [i32; 3], kind: u8) {
    let Some(Some((item, count))) = depot_at(game, depot) else {
        if let Ok(mut g) = FAN_DEPOTS.lock() {
            if let Some(m) = g.as_mut() {
                m.remove(&depot);
            }
        }
        return;
    };
    let stack = stack_of(&item, count);
    let old = FAN_DEPOTS.lock().ok().and_then(|g| g.as_ref().and_then(|m| m.get(&depot).copied()));
    let left = fan_countdown(old, kind, count, 1);
    let set = |v: Option<(u8, i32)>| {
        if let Ok(mut g) = FAN_DEPOTS.lock() {
            let map = g.get_or_insert_with(std::collections::HashMap::new);
            match v {
                Some(e) => {
                    map.insert(depot, e);
                }
                None => {
                    map.remove(&depot);
                }
            }
        }
    };
    if left == -2 {
        return;
    }
    if left > 0 {
        set(Some((kind, left)));
        return;
    }
    let Some(results) = fan_results(game, depot, kind, &stack) else {
        set(Some((kind, -1)));
        return;
    };
    set(None);
    let mut it = results.into_iter();
    let first = it.next();
    let _ = game.native_with_mod_block_entity(depot, move |e| {
        let mut list = depot_list(&e.nbt);
        if !list.is_empty() {
            list.remove(0);
        }
        if let Some(f) = first {
            list.insert(0, (f.item.to_string(), f.count));
        }
        depot_store(&mut e.nbt, &list);
    });
    for rest in it {
        let ok = depot_push_all(game, depot, &rest.item.to_string(), rest.count);
        if !ok {
            let at = [f64::from(depot[0]) + 0.5, f64::from(depot[1]) + 1.0, f64::from(depot[2]) + 0.5];
            game.spawn_item(rest, at, [0.0; 3], 10);
        }
    }
    game.native_block_entity_sync(depot);
}

// The same on the items riding a belt piece. The time an item has left travels with it (pt, pm).
fn fan_belt(game: &mut Game<'_>, belt: [i32; 3], kind: u8) {
    let Some(mut items) = belt_items_at(game, belt) else { return };
    if items.is_empty() {
        return;
    }
    let mut changed = false;
    let mut spill: Vec<ItemStack> = Vec::new();
    let mut i = 0;
    while i < items.len() {
        let old = if items[i].pt != 0 { Some((items[i].pt, items[i].pm)) } else { None };
        let left = fan_countdown(old, kind, items[i].count, 0);
        if left == -2 {
            i += 1;
            continue;
        }
        if left > 0 {
            items[i].pt = kind;
            items[i].pm = left;
            changed = true;
            i += 1;
            continue;
        }
        let stack = stack_of(&items[i].item, items[i].count);
        let seed = [belt[0] ^ (i as i32), belt[1], belt[2]];
        let Some(results) = fan_results(game, seed, kind, &stack) else {
            items[i].pt = kind;
            items[i].pm = -1;
            changed = true;
            i += 1;
            continue;
        };
        changed = true;
        let moving = items[i].moving;
        let p = items[i].p;
        items.remove(i);
        let mut first = true;
        for r in results {
            if first {
                items.insert(i, BeltItem { item: r.item.to_string(), count: r.count, p, moving, pt: 0, pm: 0 });
                i += 1;
                first = false;
                continue;
            }
            match belt_free_spot(&items) {
                Some(spot) => items.push(BeltItem { item: r.item.to_string(), count: r.count, p: spot, moving, pt: 0, pm: 0 }),
                None => spill.push(r),
            }
        }
    }
    if changed {
        let next = items;
        let _ = game.native_with_mod_block_entity(belt, move |e| belt_store(&mut e.nbt, &next));
        game.native_block_entity_sync(belt);
    }
    for s in spill {
        let at = [f64::from(belt[0]) + 0.5, f64::from(belt[1]) + 1.0, f64::from(belt[2]) + 0.5];
        game.spawn_item(s, at, [0.0, 0.1, 0.0], 10);
    }
}

// EncasedFanBlockEntity.tick: the current is laid out again now and then, the items in it are pushed along
// and processed, and so are the depots and belts in it (or under it, for a horizontal one).
fn fan_tick(game: &mut Game<'_>, pos: [i32; 3], front: [i32; 3], speed: f32) {
    if !server_side(game) {
        return;
    }
    if speed.abs() < 1.0 {
        fan_store(pos, None);
        return;
    }
    // convertToDirection: the speed about the fans facing
    let about = if front[0] + front[1] + front[2] > 0 { speed } else { -speed };
    let now = game.ticks as i64;
    let stale = match fan_lookup(pos) {
        Some(c) => c.facing != front || c.pushing != (about > 0.0) || now - c.built >= FAN_CHECK,
        None => true,
    };
    if stale {
        let c = fan_build(game, pos, front, about);
        fan_store(pos, Some(c));
    }
    let Some(cur) = fan_lookup(pos) else { return };
    if cur.reach < 0.25 {
        return;
    }
    let center = [f64::from(pos[0]) + 0.5, f64::from(pos[1]) + 0.5, f64::from(pos[2]) + 0.5];
    let flow = if cur.pushing { front } else { neg(front) };
    let first = [f64::from(pos[0] + front[0]), f64::from(pos[1] + front[1]), f64::from(pos[2] + front[2])];
    let span = f64::from(cur.reach) - 1.0;
    let mut lo = [0.0f64; 3];
    let mut hi = [0.0f64; 3];
    for k in 0..3 {
        let end = first[k] + f64::from(front[k]) * span;
        lo[k] = first[k].min(end);
        hi[k] = (first[k] + 1.0).max(end + 1.0);
    }
    let mut hits: Vec<(u32, u8)> = Vec::new();
    for d in game.dropped.iter_mut() {
        if d.stack.count == 0 {
            continue;
        }
        let p = [d.position.x, d.position.y + 0.125, d.position.z];
        if !(0..3).all(|k| p[k] >= lo[k] && p[k] <= hi[k]) {
            continue;
        }
        // AirCurrent.tickAffectedEntities: towards the flow, stronger nearer the fan
        let dist = ((p[0] - center[0]).powi(2) + (p[1] - center[1]).powi(2) + (p[2] - center[2]).powi(2)).sqrt().max(0.01);
        let acceleration = f64::from(about.abs()) / 512.0 / (dist / f64::from(cur.reach));
        let pushes = [
            f64::from(flow[0]) * acceleration - d.velocity.x,
            f64::from(flow[1]) * acceleration - d.velocity.y,
            f64::from(flow[2]) * acceleration - d.velocity.z,
        ];
        d.velocity.x += pushes[0].clamp(-5.0, 5.0) / 8.0;
        d.velocity.y += pushes[1].clamp(-5.0, 5.0) / 8.0;
        d.velocity.z += pushes[2].clamp(-5.0, 5.0) / 8.0;
        // so a dropped item glides along the current instead of jumping many blocks in one tick
        d.velocity.x = d.velocity.x.clamp(-0.6, 0.6);
        d.velocity.y = d.velocity.y.clamp(-0.6, 0.6);
        d.velocity.z = d.velocity.z.clamp(-0.6, 0.6);
        // the distance along the facing from the fans face
        let along: f64 = (0..3).map(|k| (p[k] - center[k]) * f64::from(front[k])).sum::<f64>() - 0.5;
        let kind = fan_type_at(&cur, along as f32);
        if kind != 0 {
            hits.push((d.id, kind));
        }
    }
    for (id, kind) in hits {
        fan_item(game, id, kind);
    }
    fan_entities(game, front, about, &cur, lo, hi, center);
    // (the air particles are made by the window game: fan_client)
    // depots and belts in the current, or under it when it blows sideways
    let limit = cur.reach.ceil() as i32;
    for i in 1..=limit {
        let kind = fan_type_at(&cur, i as f32 - 1.0);
        if kind == 0 {
            continue;
        }
        let at = [pos[0] + front[0] * i, pos[1] + front[1] * i, pos[2] + front[2] * i];
        let below = [at[0], at[1] - 1, at[2]];
        for spot in [at, below] {
            let name = game.native_block(spot);
            if name == DEPOT_BLOCK {
                fan_depot(game, spot, kind);
            } else if name == "create:belt" {
                fan_belt(game, spot, kind);
            }
            if front[1] != 0 {
                break;
            }
        }
    }
}

// ---- the fan on mobs and the player (AirCurrent.tickAffectedEntities and the types affectEntity) ----

static FAN_HAUNT: Mutex<Option<std::collections::HashMap<u32, i32>>> = Mutex::new(None);

fn haunt_count(id: u32) -> i32 {
    FAN_HAUNT.lock().ok().and_then(|g| g.as_ref().and_then(|m| m.get(&id).copied())).unwrap_or(0)
}

fn haunt_set(id: u32, n: i32) {
    if let Ok(mut g) = FAN_HAUNT.lock() {
        g.get_or_insert_with(std::collections::HashMap::new).insert(id, n);
    }
}

// The damage type a fan hurts a player with: the Create one when the pack carries it, else the vanilla one.
// Create fan_lava and fan_fire are fire damage that ignores armor, burning effects, no exhaustion, scaled by
// difficulty only when a living non player causes it. The engine damage list comes from the vanilla game and cannot
// take mod types, so the player is hurt with minecraft:on_fire, which has exactly those properties and tags
// (is_fire and bypasses_armor). Only the death message text differs.
fn fan_hurt_player(game: &mut Game<'_>, kind: u8, amount: f32) {
    let _ = kind;
    game.hurt_player_by("minecraft:on_fire", amount);
}

fn fan_plain(game: &mut Game<'_>, at: [f64; 3], sound: &str, volume: f32, pitch: f32) {
    let _ = game.native_play_local_sound(sound, at, volume, pitch, 0);
}

// What the air of `kind` does to the mob `i` (the type affectEntity, server side).
fn fan_mob_effect(game: &mut Game<'_>, i: usize, kind: u8) {
    use horizon_client::mobs::{Damage, DamageKind, Species};
    let species = game.mobs[i].species();
    let at = [game.mobs[i].position.x, game.mobs[i].position.y, game.mobs[i].position.z];
    match kind {
        1 => {
            if species == Species::Enderman || species == Species::SnowGolem || species == Species::Blaze {
                game.mobs[i].damage(2.0, Damage::of(DamageKind::Drown));
            }
            // extinguish_fire plays the sound itself (0.7 volume, pitch about 1.6)
            game.mobs[i].extinguish_fire();
        }
        2 | 3 => {
            if !game.mobs[i].kind.flags.fire_immune {
                let (seconds, amount, damage) = if kind == 2 { (10, 4.0, DamageKind::OnFire) } else { (2, 2.0, DamageKind::OnFire) };
                game.mobs[i].ignite_for_ticks(seconds * 20);
                game.mobs[i].damage(amount, Damage::of(damage));
            }
        }
        4 => {
            game.mobs[i].add_effect_with("minecraft:blindness", 30, 0, false, false);
            game.mobs[i].add_effect_with("minecraft:slowness", 20, 1, false, false);
            if species == Species::Horse {
                let id = game.mobs[i].id;
                let n = haunt_count(id);
                if n < 100 {
                    if n % 10 == 0 {
                        fan_plain(game, at, "minecraft:particle.soul_escape", 1.0, 1.5 * n as f32 / 100.0);
                    }
                    haunt_set(id, n + 1);
                    return;
                }
                fan_plain(game, at, "minecraft:block.fire.extinguish", 1.25, 0.65);
                let tree = game.mob_tree_nbt(i);
                if let Tag::Compound(mut nbt) = tree {
                    for key in ["UUID", "id", "Passengers"] {
                        nbt.remove(&JavaString::from(key));
                    }
                    if let Some(Tag::Compound(armor)) = nbt.remove(&JavaString::from("body_armor_item")) {
                        let item = get_text(&armor, "id");
                        if !item.is_empty() {
                            game.spawn_item(stack_of(&item, 1), at, [0.0, 0.1, 0.0], 10);
                        }
                    }
                    let dim = game.dim.id().to_string();
                    let id = game.mobs[i].id;
                    if game.native_summon(&dim, "minecraft:skeleton_horse", at, nbt).is_some() {
                        game.native_remove_mob(&dim, id);
                    }
                }
            }
        }
        _ => {}
    }
}

// AirCurrent.tickAffectedEntities for the mobs and the player in the current: pushed towards the flow and
// then affected by the type of the air where they stand.
fn fan_entities(game: &mut Game<'_>, front: [i32; 3], about: f32, cur: &FanCurrent, lo: [f64; 3], hi: [f64; 3], center: [f64; 3]) {
    use horizon_core::geometry::Vec3;
    let flow = if cur.pushing { front } else { neg(front) };
    let reach = f64::from(cur.reach);
    let corner_lo = Vec3::new(lo[0], lo[1], lo[2]);
    let corner_hi = Vec3::new(hi[0], hi[1], hi[2]);
    let along = |p: [f64; 3]| -> f32 { ((0..3).map(|k| (p[k] - center[k]) * f64::from(front[k])).sum::<f64>() - 0.5) as f32 };
    let accel = |p: [f64; 3], sneaking: bool| -> f64 {
        let dist = ((p[0] - center[0]).powi(2) + (p[1] - center[1]).powi(2) + (p[2] - center[2]).powi(2)).sqrt().max(0.01);
        f64::from(about.abs()) / if sneaking { 4096.0 } else { 512.0 } / (dist / reach)
    };
    let mut acts: Vec<(usize, u8)> = Vec::new();
    for i in 0..game.mobs.len() {
        let m = &mut game.mobs[i];
        if m.removed || !m.alive() || !m.bounds().intersects_corners(corner_lo, corner_hi) {
            continue;
        }
        let p = [m.position.x, m.position.y, m.position.z];
        let a = accel(p, false);
        let v = [m.velocity.x, m.velocity.y, m.velocity.z];
        let push: Vec<f64> = (0..3).map(|k| (f64::from(flow[k]) * a - v[k]).clamp(-5.0, 5.0) / 8.0).collect();
        m.velocity = Vec3::new(v[0] + push[0], v[1] + push[1], v[2] + push[2]);
        m.fall_distance = 0.0;
        m.needs_sync = true;
        let kind = fan_type_at(cur, along(p));
        if kind != 0 {
            acts.push((i, kind));
        }
    }
    for (i, kind) in acts {
        fan_mob_effect(game, i, kind);
    }
    // the player, then every guest of a LAN host (each swapped in as the player)
    let flying = game.creative && game.player.as_ref().map_or(false, |p| p.flying);
    let sneaking = game.player.as_ref().map_or(false, |p| p.shift_key_down);
    fan_player(game, front, flow, about, cur, lo, hi, center, sneaking, flying);
    if let Some(mut host) = game.lan.take() {
        let guests: Vec<(u32, bool, bool)> = host
            .hub
            .guests
            .iter()
            .filter(|g| host.hub.here(g) && g.loaded && !g.dead)
            .map(|g| (g.conn, g.sneaking, g.flying && g.creative()))
            .collect();
        for (conn, sneaking, flying) in guests {
            let moved = game.as_guest(&mut host, conn, |g| fan_player(g, front, flow, about, cur, lo, hi, center, sneaking, flying));
            if let Some(Some(v)) = moved {
                game.send_guest_motion(&host, conn, Some(v));
            }
        }
        game.lan = Some(host);
    }
}

// The fan on the player that is swapped in as the player (the host, or a guest): not one flying in creative,
// nor a spectator. Returns the new velocity so a guest can be told of it.
fn fan_player(
    game: &mut Game<'_>,
    front: [i32; 3],
    flow: [i32; 3],
    about: f32,
    cur: &FanCurrent,
    lo: [f64; 3],
    hi: [f64; 3],
    center: [f64; 3],
    sneaking: bool,
    flying: bool,
) -> Option<horizon_core::geometry::Vec3> {
    use horizon_core::geometry::Vec3;
    let corner_lo = Vec3::new(lo[0], lo[1], lo[2]);
    let corner_hi = Vec3::new(hi[0], hi[1], hi[2]);
    let p = game.player.as_mut()?;
    if flying || p.spectator || !p.bounds().intersects_corners(corner_lo, corner_hi) {
        return None;
    }
    let at = [p.position.x, p.position.y, p.position.z];
    let dist = ((at[0] - center[0]).powi(2) + (at[1] - center[1]).powi(2) + (at[2] - center[2]).powi(2)).sqrt().max(0.01);
    let a = f64::from(about.abs()) / if sneaking { 4096.0 } else { 512.0 } / (dist / f64::from(cur.reach));
    let v = [p.velocity.x, p.velocity.y, p.velocity.z];
    let push: Vec<f64> = (0..3).map(|k| (f64::from(flow[k]) * a - v[k]).clamp(-5.0, 5.0) / 8.0).collect();
    p.velocity = Vec3::new(v[0] + push[0], v[1] + push[1], v[2] + push[2]);
    p.fall_distance = 0.0;
    let velocity = p.velocity;
    let along = ((0..3).map(|k| (at[k] - center[k]) * f64::from(front[k])).sum::<f64>() - 0.5) as f32;
    match fan_type_at(cur, along) {
        1 => {
            if let Some(p) = game.player.as_mut() {
                if p.fire_ticks > 0 {
                    p.fire_ticks = 0;
                    fan_plain(game, at, "minecraft:block.fire.extinguish", 0.7, 1.6);
                }
            }
        }
        kind @ (2 | 3) => {
            if let Some(p) = game.player.as_mut() {
                let _ = p.ignite_for_ticks(if kind == 2 { 200 } else { 40 });
            }
            fan_hurt_player(game, kind, if kind == 2 { 4.0 } else { 2.0 });
        }
        4 => {
            // MobEffectInstance(effect, ticks, amplifier, false, false): not ambient, no icon or particles
            for (effect, ticks, amp) in [("blindness", 30, 0), ("slowness", 20, 1)] {
                let mut e = horizon_client::effects::EffectInstance::new(effect, ticks, amp);
                e.ambient = false;
                e.visible = false;
                game.potions.effects.add(e);
            }
        }
        _ => {}
    }
    Some(velocity)
}

// ---- fan particles (AirCurrent.tick, FanProcessingType.morphAirFlow and spawnProcessingParticles) ----

static FAN_RNG: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0x9E37_79B9_7F4A_7C15);

// A random number in 0..1.
fn fan_rand() -> f32 {
    use std::sync::atomic::Ordering::Relaxed;
    let mut x = FAN_RNG.load(Relaxed);
    x ^= x << 13;
    x ^= x >> 7;
    x ^= x << 17;
    FAN_RNG.store(x, Relaxed);
    ((x >> 40) as f32) / 16_777_216.0
}

// Color.mixColors of two 0xRRGGBB colors.
fn fan_mix(a: u32, b: u32, t: f32) -> [f32; 3] {
    let channel = |shift: u32| -> f32 {
        let x = ((a >> shift) & 255) as f32;
        let y = ((b >> shift) & 255) as f32;
        (x + (y - x) * t) / 255.0
    };
    [channel(16), channel(8), channel(0)]
}

// The owner tag a fan gives its air particles (never zero), so that each fan steers only its own.
fn fan_tag(pos: [i32; 3]) -> i64 {
    let x = i64::from(pos[0]) & 0x1F_FFFF;
    let y = i64::from(pos[1]) & 0x1F_FFFF;
    let z = i64::from(pos[2]) & 0x1F_FFFF;
    ((x << 42) ^ (z << 21) ^ y) | 1
}

// AirCurrent.tick: with the particle density chance (one half) an air particle appears at the fans face when it
// blows, or at the far end of the current when it sucks, jittered a quarter block on every axis. The engine draws
// it as the pack particle create:air_flow (the engine edit gives it the owner tag), and fan_steer_particles then
// moves it every tick the way AirFlowParticle.tick does.
fn fan_air_particles(game: &mut Game<'_>, pos: [i32; 3], front: [i32; 3], cur: &FanCurrent, center: [f64; 3]) {
    use horizon_client::particles::ParticleOptions;
    if fan_rand() >= 0.5 || cur.reach <= 0.0 {
        return;
    }
    let offset = if cur.pushing { 0.5 } else { f64::from(cur.reach) + 0.5 };
    let mut at = [0.0; 3];
    for k in 0..3 {
        at[k] = center[k] + f64::from(front[k]) * offset + f64::from(fan_rand() * 2.0 - 1.0) * 0.25;
    }
    let mut air = ParticleOptions::named("create:air_flow");
    air.color = [238.0 / 255.0, 238.0 / 255.0, 238.0 / 255.0, 0.25];
    game.particles.add_with(&air, at, [0.0; 3], true, true);
    let tag = fan_tag(pos);
    game.particles.steer_mod(&mut |p, _| {
        if p.tag == -1 {
            p.tag = tag;
        }
    });
}

// AirFlowParticle.tick for every air particle of the fan at `pos`: it goes when it leaves the current (the bounds
// grown a quarter block, or a distance outside -0.25 to the reach plus one), moves by the flow times 0.125 times
// (reach - (distance - 1)) times one half, takes the colour and sprite of the air at its distance (morphAirFlow),
// and may shed the extra particle of that air along its last motion.
fn fan_steer_particles(game: &mut Game<'_>, pos: [i32; 3], front: [i32; 3], cur: &FanCurrent, lo: [f64; 3], hi: [f64; 3], center: [f64; 3]) {
    use horizon_client::particles::{ParticleOptions, ParticleType};
    let tag = fan_tag(pos);
    let flow = if cur.pushing { front } else { neg(front) };
    let reach = f64::from(cur.reach);
    let mut extras: Vec<(ParticleOptions, [f64; 3], [f64; 3])> = Vec::new();
    game.particles.steer_mod(&mut |p, sprites| {
        if p.tag != tag {
            return;
        }
        if !(0..3).all(|k| p.position[k] >= lo[k] - 0.25 && p.position[k] <= hi[k] + 0.25) {
            p.kill();
            return;
        }
        let dist = (0..3).map(|k| (p.position[k] - center[k]) * f64::from(front[k])).sum::<f64>().abs() - 0.5;
        if dist > reach + 1.0 || dist < -0.25 {
            p.kill();
            return;
        }
        let speed = 0.125 * (reach - (dist - 1.0)) * 0.5;
        let kind = fan_type_at(cur, dist as f32);
        let t = fan_rand();
        let (rgb, alpha) = match kind {
            1 => (fan_mix(4_495_871, 2_258_943, t), 1.0),
            2 => (fan_mix(16_729_088, 16_746_581, t), 0.5),
            3 => (fan_mix(0, 5_592_405, t), 1.0),
            4 => (fan_mix(0, 1_205_608, t), 1.0),
            _ => (fan_mix(15_658_734, 15_658_734, 0.0), 0.25),
        };
        p.rgba = [rgb[0], rgb[1], rgb[2], alpha];
        let pick = if kind == 0 {
            (dist / reach * 8.0 + f64::from((fan_rand() * 4.0) as i32)).clamp(0.0, 7.0) as usize
        } else {
            (fan_rand() * 3.0) as usize
        };
        if !sprites.is_empty() {
            p.show_sprite(sprites[pick * (sprites.len() - 1) / 7]);
        }
        // spawnExtraParticle: the particle position, the motion it had until now times the multiplier
        let lava = || ParticleOptions::block(ParticleType::Block, String::from("block/lava_still"), 0x00FF_FFFF);
        let list: Vec<(ParticleOptions, f32, f64)> = match kind {
            1 => vec![
                (ParticleOptions::simple(ParticleType::Bubble), 0.03125, 0.125),
                (ParticleOptions::simple(ParticleType::BubblePop), 0.03125, 0.125),
            ],
            2 => vec![(ParticleOptions::simple(ParticleType::Flame), 0.03125, 0.25), (lava(), 0.0625, 0.25)],
            3 => vec![
                (ParticleOptions::simple(ParticleType::Smoke), 0.03125, 0.125),
                (ParticleOptions::simple(ParticleType::LargeSmoke), 0.03125, 0.125),
            ],
            4 => vec![
                (ParticleOptions::simple(ParticleType::SoulFireFlame), 0.0078125, 0.125),
                (ParticleOptions::simple(ParticleType::Smoke), 0.03125, 0.125),
            ],
            _ => Vec::new(),
        };
        for (options, chance, multiplier) in list {
            if fan_rand() < chance {
                let w = [p.velocity[0] * multiplier, p.velocity[1] * multiplier, p.velocity[2] * multiplier];
                extras.push((options, p.position, w));
            }
        }
        p.velocity = [f64::from(flow[0]) * speed, f64::from(flow[1]) * speed, f64::from(flow[2]) * speed];
    });
    for (options, at, v) in extras {
        game.particles.add_with(&options, at, v, true, true);
    }
}

// spawnProcessingParticles for an item being processed at `at`: one tick in eight.
// The server side only notes where an item is being processed; the window game shows it (fan_client).
static FAN_FX: Mutex<Vec<(u8, [f64; 3])>> = Mutex::new(Vec::new());

fn fan_process_particles(_game: &mut Game<'_>, kind: u8, at: [f64; 3]) {
    if let Ok(mut g) = FAN_FX.lock() {
        if g.len() < 64 {
            g.push((kind, at));
        }
    }
}

// What the player sees of the fans, in the window game: the air in every current near them (and the extra
// particles of the air) and the particles and sounds of the items being processed.
fn fan_client(game: &mut Game<'_>) {
    let Some(p) = game.native_player() else { return };
    let seen: Vec<([i32; 3], FanCurrent)> = match FAN_CURRENTS.lock() {
        Ok(g) => g.as_ref().map(|m| m.iter().map(|(k, v)| (*k, v.clone())).collect()).unwrap_or_default(),
        Err(_) => Vec::new(),
    };
    for (pos, cur) in seen {
        let (dx, dy, dz) = (f64::from(pos[0]) + 0.5 - p.x, f64::from(pos[1]) + 0.5 - p.y, f64::from(pos[2]) + 0.5 - p.z);
        if dx * dx + dy * dy + dz * dz > 64.0 * 64.0 || cur.reach < 0.25 || game.native_block(pos) != "create:encased_fan" {
            continue;
        }
        let front = cur.facing;
        let center = [f64::from(pos[0]) + 0.5, f64::from(pos[1]) + 0.5, f64::from(pos[2]) + 0.5];
        let first = [f64::from(pos[0] + front[0]), f64::from(pos[1] + front[1]), f64::from(pos[2] + front[2])];
        let span = f64::from(cur.reach) - 1.0;
        let mut lo = [0.0f64; 3];
        let mut hi = [0.0f64; 3];
        for k in 0..3 {
            let end = first[k] + f64::from(front[k]) * span;
            lo[k] = first[k].min(end);
            hi[k] = (first[k] + 1.0).max(end + 1.0);
        }
        fan_air_particles(game, pos, front, &cur, center);
        fan_steer_particles(game, pos, front, &cur, lo, hi, center);
    }
    let list = match FAN_FX.lock() {
        Ok(mut g) => std::mem::take(&mut *g),
        Err(_) => return,
    };
    for (kind, at) in list {
        fan_process_particles_now(game, kind, at);
    }
}

fn fan_process_particles_now(game: &mut Game<'_>, kind: u8, at: [f64; 3]) {
    use horizon_client::particles::{ParticleOptions, ParticleType};
    if kind == 0 || fan_rand() >= 0.125 {
        return;
    }
    let up = |dy: f64| [at[0], at[1] + dy, at[2]];
    match kind {
        1 => {
            // a dust of colour 0x0055FF and a spit, each at its own random spot, rising at 0.125
            let dust = ParticleOptions::dust([0.0, 85.0 / 255.0, 1.0], 1.0);
            let spit = ParticleOptions::simple(ParticleType::Spit);
            for options in [dust, spit] {
                let spot = [at[0] + f64::from(fan_rand() - 0.5) * 0.5, at[1] + 0.5, at[2] + f64::from(fan_rand() - 0.5) * 0.5];
                game.particles.add_with(&options, spot, [0.0, 0.125, 0.0], true, true);
            }
        }
        2 => game.particles.add_with(&ParticleOptions::simple(ParticleType::LargeSmoke), up(0.25), [0.0, 0.0625, 0.0], true, true),
        3 => game.particles.add_with(&ParticleOptions::simple(ParticleType::Poof), up(0.25), [0.0, 0.0625, 0.0], true, true),
        4 => {
            // the spot is moved 0.15 along a random direction (flattened to a twentieth in height)
            let mut off = [f64::from(fan_rand() - 0.5) * 2.0, f64::from(fan_rand() - 0.5) * 2.0 * 0.05, f64::from(fan_rand() - 0.5) * 2.0];
            let len = (off[0] * off[0] + off[1] * off[1] + off[2] * off[2]).sqrt().max(1.0e-6);
            for o in &mut off {
                *o = *o / len * 0.15;
            }
            let spot = [at[0] + off[0], at[1] + off[1], at[2] + off[2]];
            game.particles.add_with(&ParticleOptions::simple(ParticleType::SoulFireFlame), [spot[0], spot[1] + 0.45, spot[2]], [0.0, 0.0, 0.0], true, true);
            if fan_rand() < 0.5 {
                game.particles.add_with(&ParticleOptions::simple(ParticleType::Smoke), [spot[0], spot[1] + 0.25, spot[2]], [0.0, 0.0, 0.0], true, true);
            }
        }
        _ => {}
    }
}

// ---- the chute and the smart chute ----
// An item falls through a chute a fifth of a block a tick (it is kept in thousandths of the blocks height,
// 1000 at the top). An empty chute takes up to 16 of an item out of the inventory above it (not from a chute:
// that one hands its item down itself) and catches the items lying on its top. At its bottom it gives its
// item to the inventory below, the chute it leads into (below, or below and ahead for a diagonal one), or
// drops it below when nothing solid is there; while it can do none the item waits half way. The smart chute
// has a filter (what it takes in) and a count (how much it extracts), and a redstone signal pauses it.

const CHUTE: &str = "create:chute";
const SMART_CHUTE: &str = "create:smart_chute";
const CHUTE_BE: &str = "create:chute_be";
const CHUTE_TOP: i32 = 1000;
const CHUTE_MIDDLE: i32 = 500;
const CHUTE_FALL: i32 = 200;
const CHUTE_EXTRACT: u32 = 16;

fn is_chute_name(name: &str) -> bool {
    name == CHUTE || name == SMART_CHUTE
}

// The facing of the chute at `p` (down, or the way a diagonal one leads) and whether it is open at the top.
fn chute_info(game: &Game<'_>, p: [i32; 3]) -> Option<([i32; 3], bool)> {
    let name = game.native_block(p);
    if !is_chute_name(&name) {
        return None;
    }
    let facing = if name == SMART_CHUTE {
        [0, -1, 0]
    } else {
        parse_dir(&game.native_block_property(p, "facing")?)?
    };
    // ChuteBlock.isOpen: a vertical chute (encased too), or one that is an intersection
    let shape = game.native_block_property(p, "shape");
    let open = name == SMART_CHUTE || facing == [0, -1, 0] || shape.as_deref() == Some("intersection");
    Some((facing, open))
}

fn chute_item(n: &Compound) -> Option<(String, u32)> {
    let item = get_text(n, "it");
    let count = get_int(n, "ic", 0);
    if item.is_empty() || count <= 0 {
        None
    } else {
        Some((item, count as u32))
    }
}

fn chute_set(n: &mut Compound, item: Option<(String, u32)>, timer: i32) {
    match item {
        Some((name, count)) => {
            n.insert(JavaString::from("it"), Tag::String(JavaString::from(name.as_str())));
            put_int(n, "ic", count as i32);
            put_int(n, "tm", timer);
        }
        None => {
            n.remove(&JavaString::from("it"));
            put_int(n, "ic", 0);
            put_int(n, "tm", 0);
            put_int(n, "mv", 0);
        }
    }
}

// Whether something with items is at `p`: one of our storages, a millstone, or a container.
fn chute_inventory(game: &mut Game<'_>, p: [i32; 3]) -> bool {
    if chute_info(game, p).is_some() {
        return false;
    }
    if funnel_storage(game, p) != 0 || game.native_block(p) == "create:millstone" {
        return true;
    }
    let dim = game.dim.id().to_string();
    game.native_container_slots(&dim, p, Direction::Up).is_some()
}

// The chute an item leaves the one at `pos` into (getTargetChute): below, or below and ahead for a diagonal one.
fn chute_target(game: &Game<'_>, pos: [i32; 3], facing: [i32; 3]) -> Option<[i32; 3]> {
    let mut at = [pos[0], pos[1] - 1, pos[2]];
    if facing[1] == 0 {
        at = [at[0] - facing[0], at[1], at[2] - facing[2]];
    }
    chute_info(game, at).map(|_| at)
}

// Whether anything at the bottom could take the item: an inventory below, the chute it leads into, or room
// to drop it.
fn chute_way_down(game: &mut Game<'_>, pos: [i32; 3], facing: [i32; 3]) -> bool {
    let below = [pos[0], pos[1] - 1, pos[2]];
    if chute_inventory(game, below) || chute_target(game, pos, facing).is_some() {
        return true;
    }
    if facing[1] == 0 {
        return false;
    }
    let funnel_down = game.native_block(below).ends_with("_funnel")
        && game.native_block_property(below, "facing").as_deref() == Some("down");
    let state = game.world.block(below[0], below[1], below[2]);
    let full = game.res.facts().get(state).full_collision;
    !funnel_down && !full
}

// A millstone takes what it can mill, into its input (up to nine stacks).
fn mill_give(game: &mut Game<'_>, p: [i32; 3], item: &str, count: u32) -> u32 {
    if recipe_for(game, "create:milling", item).is_none() {
        return 0;
    }
    let item = item.to_string();
    let added = game
        .native_with_mod_block_entity(p, move |e| {
            let mut list = pair_list(&e.nbt, "mi");
            let n = stacks_add(&mut list, &item, count, MILL_SLOTS);
            if n > 0 {
                pair_store(&mut e.nbt, "mi", &list);
            }
            n
        })
        .unwrap_or(0);
    if added > 0 {
        game.native_block_entity_sync(p);
    }
    added
}

// Another chute takes the stack when it is empty (ChuteItemHandler.insertItem); a smart one also asks its
// filter and its signal.
fn chute_give(game: &mut Game<'_>, pos: [i32; 3], item: &str, count: u32) -> u32 {
    chute_give_at(game, pos, item, count, CHUTE_TOP)
}

// The same, the item starting `start` thousandths up the chute.
fn chute_give_at(game: &mut Game<'_>, pos: [i32; 3], item: &str, count: u32, start: i32) -> u32 {
    let smart = game.native_block(pos) == SMART_CHUTE;
    if smart && game.native_block_property(pos, "powered").map(|v| v == "true").unwrap_or(false) {
        return 0;
    }
    let item = item.to_string();
    let took = game
        .native_with_mod_block_entity(pos, move |e| {
            if chute_item(&e.nbt).is_some() {
                return false;
            }
            if smart {
                let f = get_text(&e.nbt, "flt");
                if !f.is_empty() && f != item {
                    return false;
                }
            }
            chute_set(&mut e.nbt, Some((item, count)), start);
            put_int(&mut e.nbt, "mv", 1);
            true
        })
        .unwrap_or(false);
    if took {
        game.native_block_entity_sync(pos);
        count
    } else {
        0
    }
}

// What the chute hands to the inventory below, else to the chute it leads into, else drops (handleDownwardOutput).
// How many of the stack went.
fn chute_output(game: &mut Game<'_>, pos: [i32; 3], facing: [i32; 3], item: &str, count: u32) -> u32 {
    let below = [pos[0], pos[1] - 1, pos[2]];
    if chute_info(game, below).is_none() && chute_inventory(game, below) {
        let taken = if game.native_block(below) == "create:millstone" {
            mill_give(game, below, item, count)
        } else {
            funnel_deliver(game, below, item, count, Direction::Up, false, None)
        };
        // a full one below stops a straight chute; a diagonal one tries its chute
        if taken > 0 || facing == [0, -1, 0] {
            return taken;
        }
    }
    if let Some(target) = chute_target(game, pos, facing) {
        return chute_give(game, target, item, count);
    }
    if facing[1] == 0 || !chute_way_down(game, pos, facing) {
        return 0;
    }
    let at = [f64::from(pos[0]) + 0.5, f64::from(pos[1]) + 0.5 - 12.0 / 16.0, f64::from(pos[2]) + 0.5];
    game.spawn_item(stack_of(item, count), at, [0.0, -0.25, 0.0], 10);
    count
}

// ---- air in chutes: a fan below pushes items up, one above pulls them (ChuteBlockEntity push and pull) ----

// The chutes that lead into the one at `pos`: the one above it (facing down) and the ones beside the block above
// that lead into this column.
fn chute_inputs(game: &Game<'_>, pos: [i32; 3]) -> Vec<[i32; 3]> {
    let mut out = Vec::new();
    let up = [pos[0], pos[1] + 1, pos[2]];
    if let Some((f, _)) = chute_info(game, up) {
        if f == [0, -1, 0] {
            out.push(up);
        }
    }
    for f in [[1, 0, 0], [-1, 0, 0], [0, 0, 1], [0, 0, -1]] {
        let side = [pos[0] + f[0], pos[1] + 1, pos[2] + f[2]];
        if let Some((facing, _)) = chute_info(game, side) {
            if facing == f {
                out.push(side);
            }
        }
    }
    out
}

// The speed of an encased fan at `p` that faces `facing`, else None.
fn chute_fan_speed(game: &mut Game<'_>, p: [i32; 3], facing: &str) -> Option<f32> {
    if game.native_block(p) != "create:encased_fan" || game.native_block_property(p, "facing").as_deref() != Some(facing) {
        return None;
    }
    game.native_with_mod_block_entity(p, |e| get_f32(&e.nbt, "speed"))
}

// ChuteBlockEntity.calculatePull: a fan above facing down, else what the chutes leading in pull.
fn chute_pull(game: &mut Game<'_>, pos: [i32; 3], depth: u32) -> f32 {
    if let Some(s) = chute_fan_speed(game, [pos[0], pos[1] + 1, pos[2]], "down") {
        return s;
    }
    if depth > 24 {
        return 0.0;
    }
    let mut sum = 0.0;
    for input in chute_inputs(game, pos) {
        sum += chute_pull(game, input, depth + 1);
    }
    sum
}

// ChuteBlockEntity.calculatePush: a fan below facing up, else what the chute it leads into pushes, shared
// between the chutes leading into that one.
fn chute_push(game: &mut Game<'_>, pos: [i32; 3], depth: u32) -> f32 {
    if let Some(s) = chute_fan_speed(game, [pos[0], pos[1] - 1, pos[2]], "up") {
        return s;
    }
    if depth > 24 {
        return 0.0;
    }
    let Some((facing, _)) = chute_info(game, pos) else { return 0.0 };
    let Some(target) = chute_target(game, pos, facing) else { return 0.0 };
    let branches = chute_inputs(game, target).len().max(1) as f32;
    chute_push(game, target, depth + 1) / branches
}

// ChuteBlockEntity.getItemMotion: blocks a tick, down (negative) by default, up with air blowing up.
fn chute_motion(game: &mut Game<'_>, pos: [i32; 3]) -> f32 {
    let air = (chute_push(game, pos, 0) + chute_pull(game, pos, 0)) * 0.015625;
    let air = air.clamp(-20.0, 20.0);
    (air + if air <= 0.0 { -4.0 } else { 0.0 }) / 20.0
}

// handleUpwardOutput(simulate = true): whether the item can leave at the top.
fn chute_way_up(game: &mut Game<'_>, pos: [i32; 3], open: bool) -> bool {
    let above = [pos[0], pos[1] + 1, pos[2]];
    if open && chute_info(game, above).is_none() && chute_inventory(game, above) {
        return true;
    }
    let inputs = chute_inputs(game, pos);
    for input in &inputs {
        let smart = game.native_block(*input) == SMART_CHUTE;
        let powered = smart && game.native_block_property(*input, "powered").map(|v| v == "true").unwrap_or(false);
        let empty = game.native_with_mod_block_entity(*input, |e| chute_item(&e.nbt).is_none()).unwrap_or(false);
        if empty && !powered {
            return true;
        }
    }
    if game.native_block(above).ends_with("_funnel") && game.native_block_property(above, "facing").as_deref() == Some("up") {
        return false;
    }
    let state = game.world.block(above[0], above[1], above[2]);
    if game.res.facts().get(state).full_collision {
        return false;
    }
    inputs.is_empty()
}

// What the chute hands up at its top: the inventory above (when open), a chute leading in, else it throws the
// item up. How many of the stack went.
fn chute_up_output(game: &mut Game<'_>, pos: [i32; 3], open: bool, item: &str, count: u32, motion: f32) -> u32 {
    let above = [pos[0], pos[1] + 1, pos[2]];
    if open && chute_info(game, above).is_none() && chute_inventory(game, above) {
        let taken = if game.native_block(above) == "create:millstone" {
            mill_give(game, above, item, count)
        } else {
            funnel_deliver(game, above, item, count, Direction::Down, false, None)
        };
        return taken;
    }
    for input in chute_inputs(game, pos) {
        let taken = chute_give_at(game, input, item, count, 0);
        if taken > 0 {
            return taken;
        }
    }
    let at = [f64::from(pos[0]) + 0.5, f64::from(pos[1]) + 1.0, f64::from(pos[2]) + 0.5];
    game.spawn_item(stack_of(item, count), at, [0.0, f64::from(motion) * 2.0, 0.0], 10);
    count
}

// ChuteBlock.updateChuteState: a diagonal chute with no chute below and behind it turns vertical; the chutes
// leading into the block above from the four sides decide the shape (an intersection when two opposite sides
// or more than the one it continues from lead in; a diagonal chute continuing a diagonal line is plain).
fn chute_shape(game: &mut Game<'_>, pos: [i32; 3]) {
    if game.native_block(pos) != CHUTE {
        return;
    }
    let Some((facing, _)) = chute_info(game, pos) else { return };
    let shape = game.native_block_property(pos, "shape").unwrap_or_default();
    let down = facing == [0, -1, 0];
    if !down {
        let behind = [pos[0] - facing[0], pos[1] - 1, pos[2] - facing[2]];
        if chute_info(game, behind).is_none() {
            game.native_set_block_property(pos, "facing", "down");
            game.native_set_block_property(pos, "shape", "normal");
            return;
        }
    }
    let dirs = [[0, 0, -1], [0, 0, 1], [1, 0, 0], [-1, 0, 0]];
    let mut lead = [false; 4];
    let mut amount = 0;
    for (i, f) in dirs.iter().enumerate() {
        let side = [pos[0] + f[0], pos[1] + 1, pos[2] + f[2]];
        if game.native_block(side) == CHUTE && chute_info(game, side).map(|c| c.0) == Some(*f) {
            lead[i] = true;
            amount += 1;
        }
    }
    let above = [pos[0], pos[1] + 1, pos[2]];
    let want = if down {
        if amount == 0 {
            if shape == "intersection" { "normal" } else { shape.as_str() }
        } else {
            "intersection"
        }
    } else if amount == 0 {
        "intersection"
    } else if (lead[0] && lead[1]) || (lead[2] && lead[3]) {
        "intersection"
    } else {
        let index = dirs.iter().position(|d| *d == facing).unwrap_or(0);
        let above_down = chute_info(game, above).map_or(false, |c| c.0 == [0, -1, 0]);
        let funnel_down = game.native_block(above).ends_with("_funnel")
            && game.native_block_property(above, "facing").as_deref() == Some("down");
        if amount == 1 && lead[index] && !above_down && !funnel_down {
            if shape == "encased" { "encased" } else { "normal" }
        } else {
            "intersection"
        }
    };
    if want != shape {
        game.native_set_block_property(pos, "shape", want);
    }
}

// One tick of a chute on the server (ChuteBlockEntity.tick). True when clients need a fresh picture.
fn chute_tick(game: &mut Game<'_>, pos: [i32; 3], nbt: &mut Compound) -> bool {
    if !server_side(game) {
        return false;
    }
    let Some((facing, open)) = chute_info(game, pos) else { return false };
    let smart = game.native_block(pos) == SMART_CHUTE;
    let dim = game.dim.id().to_string();
    let now = game.ticks as i64;
    let phase = (now + i64::from(pos[0]) + i64::from(pos[2])).rem_euclid(2);
    let mut changed = false;
    let mut paused = false;
    if smart {
        let on = game.native_neighbor_signal(&dim, pos) > 0;
        let was = game.native_block_property(pos, "powered").map(|v| v == "true").unwrap_or(false);
        if on != was {
            game.native_set_block_property(pos, "powered", if on { "true" } else { "false" });
        }
        paused = on;
    }
    if (now + i64::from(pos[0]) + i64::from(pos[2])).rem_euclid(4) == 0 {
        chute_shape(game, pos);
    }
    let above = [pos[0], pos[1] + 1, pos[2]];
    let above_chute = chute_info(game, above);
    let fed = above_chute.map_or(false, |(f, _)| f == [0, -1, 0]);
    let filter = if smart { get_text(nbt, "flt") } else { String::new() };
    let mut held = chute_item(nbt);
    let motion = chute_motion(game, pos);
    if held.is_none() && !paused && phase == 0 && motion > 0.0 {
        // air blowing up: it takes from the inventory below
        let below = [pos[0], pos[1] - 1, pos[2]];
        if chute_info(game, below).is_none() && funnel_storage(game, below) != 3 {
            let amount = if smart { get_int(nbt, "cnt", CHUTE_EXTRACT as i32).clamp(1, 64) as u32 } else { CHUTE_EXTRACT };
            if let Some((name, count)) = storage_take(game, below, amount, Direction::Up, &filter) {
                chute_set(nbt, Some((name.clone(), count)), 0);
                put_int(nbt, "mv", 1);
                return true;
            }
        }
    }
    if held.is_none() && !paused && phase == 0 && motion < 0.0 {
        // the items lying on its top fall in (a whole stack), when it is open and no chute leads into it
        if open && !fed {
            let (x, y, z) = (f64::from(pos[0]), f64::from(pos[1]), f64::from(pos[2]));
            let found = game.native_item_entities(&dim, [x + 0.1, y + 1.0, z + 0.1], [x + 0.9, y + 1.6, z + 0.9]);
            for e in found {
                if e.stack.count == 0 {
                    continue;
                }
                let name = e.stack.item.to_string();
                if !filter.is_empty() && name != filter {
                    continue;
                }
                let mut gone = e.stack.clone();
                gone.count = 0;
                if game.native_set_item_entity(&dim, e.id, gone) {
                    chute_set(nbt, Some((name.clone(), e.stack.count)), CHUTE_TOP);
                    put_int(nbt, "mv", 1);
                    held = Some((name, e.stack.count));
                    changed = true;
                    break;
                }
            }
        }
        // else the inventory above, unless it is a chute
        if held.is_none() && above_chute.is_none() && funnel_storage(game, above) != 3 {
            let amount = if smart { get_int(nbt, "cnt", CHUTE_EXTRACT as i32).clamp(1, 64) as u32 } else { CHUTE_EXTRACT };
            if let Some((name, count)) = storage_take(game, above, amount, Direction::Down, &filter) {
                chute_set(nbt, Some((name.clone(), count)), CHUTE_TOP);
                put_int(nbt, "mv", 1);
                held = Some((name, count));
                changed = true;
            }
        }
        if held.is_some() {
            return true;
        }
    }
    let Some((name, count)) = held else { return changed };
    let tm = get_int(nbt, "tm", CHUTE_TOP);
    let step = (motion * 1000.0).round() as i32;
    let mut next = tm + step;
    if step < 0 {
        if next < CHUTE_MIDDLE && !chute_way_down(game, pos, facing) {
            next = CHUTE_MIDDLE;
        } else if next < 0 {
            let taken = chute_output(game, pos, facing, &name, count);
            if taken >= count {
                chute_set(nbt, None, 0);
            } else if taken > 0 {
                chute_set(nbt, Some((name, count - taken)), CHUTE_MIDDLE);
            } else {
                put_int(nbt, "tm", CHUTE_MIDDLE);
            }
            put_int(nbt, "mv", 0);
            return true;
        }
    } else if step > 0 {
        if next > CHUTE_MIDDLE && !chute_way_up(game, pos, open) {
            next = CHUTE_MIDDLE;
        } else if next > CHUTE_TOP {
            let taken = chute_up_output(game, pos, open, &name, count, motion);
            if taken >= count {
                chute_set(nbt, None, 0);
            } else if taken > 0 {
                chute_set(nbt, Some((name, count - taken)), CHUTE_MIDDLE);
            } else {
                put_int(nbt, "tm", CHUTE_MIDDLE);
            }
            put_int(nbt, "mv", 0);
            return true;
        }
    }
    put_int(nbt, "tm", next);
    let moving = if next != tm { 1 } else { 0 };
    let was = get_int(nbt, "mv", 0);
    put_int(nbt, "mv", moving);
    changed || next != tm || was != moving
}

// A click on a chute. A wrench takes the encasing off, an industrial iron block encases it. The smart chute
// takes any item as its filter (the same item again clears it) and an empty hand steps its count through
// 1, 2, 4, 8, 16, 32 and 64. True when the click was used.
fn chute_click(game: &mut Game<'_>, pos: [i32; 3], smart: bool, held: Option<&str>) -> bool {
    if !smart {
        // ChuteBlock.onWrenched and useItemOn
        let shape = game.native_block_property(pos, "shape").unwrap_or_default();
        let down = chute_info(game, pos).map_or(false, |c| c.0 == [0, -1, 0]);
        if held == Some("create:wrench") {
            if shape == "intersection" {
                return false;
            }
            if shape == "encased" {
                game.native_set_block_property(pos, "shape", "normal");
                sfx(game, "minecraft:block.metal.break", pos, 1.0, 0.8);
            } else if down {
                game.native_set_block_property(pos, "shape", if shape == "normal" { "window" } else { "normal" });
            }
            return true;
        }
        if held == Some("create:industrial_iron_block") && shape != "encased" && shape != "intersection" {
            game.native_set_block_property(pos, "shape", "encased");
            sfx(game, "minecraft:block.netherite_block.hit", pos, 0.5, 1.05);
            return true;
        }
        return false;
    }
    match held {
        Some(item) => {
            let item = item.to_string();
            let _ = game.native_with_mod_block_entity(pos, move |e| {
                e.nbt.insert(JavaString::from("flt"), Tag::String(JavaString::from(item.as_str())));
            });
            sfx(game, "minecraft:block.iron_trapdoor.close", pos, 0.4, 1.6);
            // the box sits on the side that was clicked
            if let Some(face) = click_face(game, pos) {
                if face[1] == 0 {
                    let name = dir_name(face).to_string();
                    let _ = game.native_with_mod_block_entity(pos, move |e| {
                        e.nbt.insert(JavaString::from("fs"), Tag::String(JavaString::from(name.as_str())));
                    });
                }
            }
            say(game, "Smart chute: filter set");
        }
        None => {
            let now = game.native_with_mod_block_entity(pos, |e| get_int(&e.nbt, "cnt", 16)).unwrap_or(16);
            let next = match now {
                1 => 2,
                2 => 4,
                4 => 8,
                8 => 16,
                16 => 32,
                32 => 64,
                _ => 1,
            };
            let _ = game.native_with_mod_block_entity(pos, move |e| put_int(&mut e.nbt, "cnt", next));
            say(game, &("Smart chute: ".to_string() + &next.to_string() + " items at a time"));
        }
    }
    game.native_block_entity_sync(pos);
    true
}

// The item in the chute, drawn at its height (and ahead of the block, for a diagonal chute).
fn chute_submit(game: &Game<'_>, state: BlockStateId, entity: &ModBlockEntity, draw: &mut BlockEntityDraw) {
    if game.res.facts().get(state).name.to_string() == SMART_CHUTE {
        let side = parse_dir(&get_text(&entity.nbt, "fs")).filter(|d| d[1] == 0).unwrap_or([0, 0, 1]);
        // Create puts the smart chute's filter slot 11/16 up the side
        filter_box_submit_at(game, side, false, Some(11.0 / 16.0), entity, draw);
    }
    let Some((name, count)) = chute_item(&entity.nbt) else { return };
    let facing = game
        .native_block_state_property(state, "facing")
        .and_then(|v| parse_dir(&v.to_string()))
        .unwrap_or([0, -1, 0]);
    let mut height = get_int(&entity.nbt, "tm", CHUTE_TOP) as f32 / 1000.0;
    if get_int(&entity.nbt, "mv", 0) == 1 {
        height -= (CHUTE_FALL as f32 / 1000.0) * draw.partial;
    }
    let height = height.clamp(0.0, 1.0);
    let ahead = if facing[1] == 0 { 1.0 - height } else { 0.0 };
    let stack = ItemStack { item: Arc::from(name.as_str()), count, damage: 0, extra: None };
    draw.push();
    draw.translate([0.5 - facing[0] as f32 * ahead, height, 0.5 - facing[2] as f32 * ahead]);
    draw.scale([0.5, 0.5, 0.5]);
    game.native_draw_item(draw, &stack, DisplayContext::Ground, None, pos_seed(&name));
    draw.pop();
}

// The filter of a brass funnel or smart chute, shown as the item on the side of its box.
fn filter_box_submit(game: &Game<'_>, face: [i32; 3], entity: &ModBlockEntity, draw: &mut BlockEntityDraw) {
    filter_box_submit_at(game, face, false, None, entity, draw);
}

// `level`: the height of the slot on a side face, in blocks (Create's filter slots: smart chute 11/16, brass tunnel 13/16).
fn filter_box_submit_at(game: &Game<'_>, face: [i32; 3], funnel_top_frame: bool, level: Option<f32>, entity: &ModBlockEntity, draw: &mut BlockEntityDraw) {
    let flt = get_text(&entity.nbt, "flt");
    filter_item_draw_at(game, draw, &flt, face, funnel_top_frame, level, None);
}

fn filter_item_draw(game: &Game<'_>, draw: &mut BlockEntityDraw, flt: &str, face: [i32; 3], funnel_top_frame: bool, level: Option<f32>) {
    filter_item_draw_at(game, draw, flt, face, funnel_top_frame, level, None);
}

// `depth`: how far from the middle of the block, along the face, the item stands (negative is inside the block).
fn filter_item_draw_at(game: &Game<'_>, draw: &mut BlockEntityDraw, flt: &str, face: [i32; 3], funnel_top_frame: bool, level: Option<f32>, depth: Option<f32>) {
    filter_item_draw_tilt(game, draw, flt, face, funnel_top_frame, level, depth, false);
}

// Where Create puts the filter box of a brass funnel (FunnelFilterSlotPositioning), as (face, offset from the middle
// along that face, height, tilted): a horizontal funnel one box tilted back 22.5 degrees, a funnel in line with the
// belt (retracted) one upright, an upright funnel one on each of its four sides near its frame.
fn funnel_slot_spec(facing: [i32; 3], on_belt: bool, inline: bool) -> Vec<([i32; 3], f32, f32, bool)> {
    if facing[1] != 0 {
        let y = if facing[1] > 0 { 2.0 / 16.0 } else { 14.0 / 16.0 };
        return [[1, 0, 0], [-1, 0, 0], [0, 0, 1], [0, 0, -1]].into_iter().map(|n| (n, 0.469, y, false)).collect();
    }
    if on_belt && inline {
        vec![(facing, 0.05, 13.0 / 16.0, false)]
    } else if on_belt {
        vec![(facing, 0.042 + 0.04, 0.75 - 0.016, true)]
    } else {
        vec![(facing, 0.034 + 0.04, 12.2 / 16.0 - 0.016, true)]
    }
}

fn filter_item_draw_tilt(game: &Game<'_>, draw: &mut BlockEntityDraw, flt: &str, face: [i32; 3], funnel_top_frame: bool, level: Option<f32>, depth: Option<f32>, tilt: bool) {
    if flt.is_empty() {
        return;
    }
    let stack = ItemStack { item: Arc::from(flt), count: 1, damage: 0, extra: None };
    draw.push();
    // a vertical funnel is only 10/16 tall: its frame square is at that height, not on the block face
    // (a funnel that points down hangs from the ceiling, so its frame is 0.135 under the middle, not at the floor)
    let reach = if face[1] != 0 && funnel_top_frame { 0.14 } else { 0.505 };
    let side = depth.unwrap_or(0.505);
    let mut at = [0.5 + face[0] as f32 * side, 0.5 + face[1] as f32 * reach, 0.5 + face[2] as f32 * side];
    if face[1] == 0 {
        if let Some(y) = level {
            at[1] = y;
        }
    }
    draw.translate(at);
    let (axis, deg) = match face {
        [0, 0, -1] => ([0.0, 1.0, 0.0], 0.0),
        [0, 0, 1] => ([0.0, 1.0, 0.0], 180.0),
        [1, 0, 0] => ([0.0, 1.0, 0.0], -90.0),
        [-1, 0, 0] => ([0.0, 1.0, 0.0], 90.0),
        [0, 1, 0] => ([1.0, 0.0, 0.0], 90.0),
        _ => ([1.0, 0.0, 0.0], -90.0),
    };
    draw.rotate_about(axis, deg, [0.0, 0.0, 0.0]);
    if tilt {
        draw.rotate_about([1.0, 0.0, 0.0], -22.5, [0.0, 0.0, 0.0]);
    }
    draw.scale([0.5, 0.5, 0.5]);
    game.native_draw_item(draw, &stack, DisplayContext::Fixed, None, pos_seed(flt));
    draw.pop();
}

// True while the player crouches (the shift key, or the crouch button of the touch controls).
fn crouching(game: &Game<'_>) -> bool {
    sneaking(game) || game.player.as_ref().map_or(false, |p| p.shift_key_down)
}

// True when the player looks at the filter box of the funnel or smart chute at `pos`: the front of a brass
// funnel, a side of a smart chute.
// A filter slot, as Create's value boxes: a square of half a block across on a face, centred where its
// FilterSlotPositioning puts it. `top` marks the mode box on top of a brass tunnel.
#[derive(Clone, Copy)]
struct FilterSlot {
    center: [f64; 3],
    normal: [i32; 3],
    top: bool,
    key: u8,
}

const SLOT_HALF: f64 = 0.25;
// Where the filter of a horizontal brass funnel hangs: how far from the middle of the block towards its open
// side, and how high.

// The slots of the block at `pos`: a brass funnel has one (on its front frame, or on its top or bottom if it
// stands upright), a smart chute one on each of its four sides, 11/16 up; a brass tunnel one on each face along its
// axis, 13/16 up, and the mode box on top.
fn filter_slots(game: &Game<'_>, pos: [i32; 3], name: &str) -> Vec<FilterSlot> {
    let at = |x: f64, y: f64, z: f64| [f64::from(pos[0]) + x, f64::from(pos[1]) + y, f64::from(pos[2]) + z];
    let mut out = Vec::new();
    if name == SMART_CHUTE {
        for n in [[1, 0, 0], [-1, 0, 0], [0, 0, 1], [0, 0, -1]] {
            out.push(FilterSlot { center: at(0.5 + f64::from(n[0]) * 0.5, 11.0 / 16.0, 0.5 + f64::from(n[2]) * 0.5), normal: n, top: false, key: 0 });
        }
    } else if name == "create:brass_funnel" {
        let f = game.native_block_property(pos, "facing").and_then(|v| parse_dir(&v)).unwrap_or([0, 1, 0]);
        let on_belt = game.native_block_property(pos, "on_belt").map(|v| v.to_string() == "true").unwrap_or(false);
        let inline = game.native_block_property(pos, "inline").map(|v| v.to_string() == "true").unwrap_or(false);
        for (n, o, y, _) in funnel_slot_spec(f, on_belt, inline) {
            out.push(FilterSlot { center: at(0.5 + f64::from(n[0]) * f64::from(o), f64::from(y), 0.5 + f64::from(n[2]) * f64::from(o)), normal: n, top: false, key: 0 });
        }
    } else if name == "create:brass_tunnel" {
        // with no belt under it a tunnel is only its plate: no filters and no mode box
        let closed = game.native_block_property(pos, "shape").map(|v| v.to_string() == "closed").unwrap_or(false);
        if closed {
            return out;
        }
        if let Some(axis) = game.native_block_property(pos, "axis").and_then(|v| tunnel_side_axis(&v.to_string())) {
            for (key, n) in tunnel_filter_faces(game, pos, axis) {
                out.push(FilterSlot { center: at(0.5 + f64::from(n[0]) * 0.5, 13.0 / 16.0, 0.5 + f64::from(n[2]) * 0.5), normal: n, top: false, key: key as u8 });
            }
        }
        out.push(FilterSlot { center: at(0.5, 1.094, 0.5), normal: [0, 1, 0], top: true, key: 0 });
    }
    out
}

// The slot the crosshair is on, if it is on one (the ray meets the square of the slot).
fn filter_slot_aimed(game: &Game<'_>, pos: [i32; 3], name: &str) -> Option<FilterSlot> {
    let (o, d) = game.aim()?;
    let mut best: Option<(f64, FilterSlot)> = None;
    for slot in filter_slots(game, pos, name) {
        let a = axis_of(slot.normal);
        if d[a].abs() < 1e-9 || d[a] * f64::from(slot.normal[a]) >= 0.0 {
            continue;
        }
        let t = (slot.center[a] - o[a]) / d[a];
        if t <= 0.0 {
            continue;
        }
        let hit = [o[0] + d[0] * t, o[1] + d[1] * t, o[2] + d[2] * t];
        let inside = (0..3).filter(|k| *k != a).all(|k| (hit[k] - slot.center[k]).abs() <= SLOT_HALF);
        if inside && best.map_or(true, |b| t < b.0) {
            best = Some((t, slot));
        }
    }
    best.map(|b| b.1)
}

fn filter_box_hit(game: &Game<'_>, pos: [i32; 3], name: &str) -> bool {
    filter_slot_aimed(game, pos, name).is_some()
}

// Create outlines a filter or settings box only while the crosshair is on that very box. This draws the same
// thin frame, as a model, around the slot being aimed at; nothing shows for the other slots of the block.
fn slot_frame_submit(game: &Game<'_>, pos: [i32; 3], name: &str, draw: &mut BlockEntityDraw) {
    let Some(slot) = filter_slot_aimed(game, pos, name) else { return };
    let a = axis_of(slot.normal);
    let mut off = [0.0f32; 3];
    for k in 0..3 {
        let mut v = slot.center[k] - f64::from(pos[k]) - 0.5;
        if k == a {
            v += f64::from(slot.normal[k]) * 0.012;
        }
        off[k] = v as f32;
    }
    let axis = match a {
        0 => "x",
        1 => "y",
        _ => "z",
    };
    draw.push();
    draw.translate(off);
    game.native_draw_block(draw, "create:slot_frame_part", &[("axis", axis)]);
    draw.pop();
}

// The slots of the block the crosshair is on shown as squares of light, the one the crosshair is on brighter, as
// Create outlines its value boxes.
#[allow(dead_code)]
fn slot_highlight_fx(game: &mut Game<'_>) {
    let Some((o, d)) = game.aim() else { return };
    let mut hit: Option<[i32; 3]> = None;
    let mut t = 0.0f64;
    while t < 5.0 {
        let q = [(o[0] + d[0] * t).floor() as i32, (o[1] + d[1] * t).floor() as i32, (o[2] + d[2] * t).floor() as i32];
        if !is_air(&game.native_block(q)) {
            hit = Some(q);
            break;
        }
        t += 0.05;
    }
    let Some(pos) = hit else { return };
    let name = game.native_block(pos);
    if name != SMART_CHUTE && name != "create:brass_funnel" && name != "create:brass_tunnel" {
        return;
    }
    let aimed = filter_slot_aimed(game, pos, &name);
    let tick = game.ticks as i32;
    for slot in filter_slots(game, pos, &name) {
        let on = aimed.map_or(false, |a| a.center == slot.center);
        let a = axis_of(slot.normal);
        let (u, v) = ((a + 1) % 3, (a + 2) % 3);
        let mut c = slot.center;
        c[a] += f64::from(slot.normal[a]) * 0.015;
        let rgb = if on { [1.0, 1.0, 0.75] } else { [0.62, 0.62, 0.55] };
        let mut budget = 60;
        let corner = |su: f64, sv: f64| {
            let mut p = c;
            p[u] += su * SLOT_HALF;
            p[v] += sv * SLOT_HALF;
            p
        };
        for (p0, p1) in [
            (corner(-1.0, -1.0), corner(1.0, -1.0)),
            (corner(1.0, -1.0), corner(1.0, 1.0)),
            (corner(1.0, 1.0), corner(-1.0, 1.0)),
            (corner(-1.0, 1.0), corner(-1.0, -1.0)),
        ] {
            glue_line(game, p0, p1, rgb, if on { 0.55 } else { 0.4 }, tick, &mut budget);
        }
    }
}

// Takes the filter off a brass funnel or smart chute.
fn filter_clear(game: &mut Game<'_>, pos: [i32; 3], what: &str) {
    let had = game
        .native_with_mod_block_entity(pos, |e| {
            let had = !get_text(&e.nbt, "flt").is_empty();
            e.nbt.insert(JavaString::from("flt"), Tag::String(JavaString::from("")));
            had
        })
        .unwrap_or(false);
    sfx(game, "minecraft:block.iron_trapdoor.open", pos, 0.4, 1.6);
    game.native_block_entity_sync(pos);
    say(game, &(what.to_string() + if had { ": filter removed" } else { ": no filter set" }));
}

// The tooltip over the crosshair while the player looks at a filter box. Create shows the same lines.
pub fn gui_layer_post(game: &mut Game<'_>, layer: &str, batch: &mut HudBatch) {
    if layer != "minecraft:crosshair" {
        return;
    }
    let Some((o, d)) = game.aim() else { return };
    let mut hit: Option<[i32; 3]> = None;
    let mut t = 0.0f64;
    while t < 5.0 {
        let p = [(o[0] + d[0] * t).floor() as i32, (o[1] + d[1] * t).floor() as i32, (o[2] + d[2] * t).floor() as i32];
        if !is_air(&game.native_block(p)) {
            hit = Some(p);
            break;
        }
        t += 0.05;
    }
    let Some(pos) = hit else { return };
    let name = game.native_block(pos);
    if name == "create:brass_tunnel" {
        if let Some(slot) = filter_slot_aimed(game, pos, &name) {
            let (title, body, hint) = if slot.top {
                let mode = game.native_with_mod_block_entity(pos, |e| get_int(&e.nbt, "mode", 0)).unwrap_or(0).clamp(0, 6);
                ("Distribution mode".to_string(), TUNNEL_MODES[mode as usize].to_string(), "Click with empty hand to change")
            } else {
                let key = ["fl0", "fl1", "fl2", "fl3"][(slot.key as usize).min(3)];
                let flt = game.native_with_mod_block_entity(pos, |e| get_text(&e.nbt, key)).unwrap_or_default();
                let body = if flt.is_empty() { "Nothing set: any item passes".to_string() } else { flt.replace("minecraft:", "").replace("create:", "") };
                ("Filter".to_string(), body, "Click with item to set, crouch and click to remove")
            };
            let lines: Vec<(String, u32)> = vec![(title, 0xFFFFFFFF), (body, 0xFFFFFF55), (hint.to_string(), 0xFF55AAFF)];
            let mut width = 0.0f32;
            for (text, _) in &lines {
                width = width.max(game.native_text_width(text));
            }
            let x = batch.width / 2.0 + 12.0;
            let y = batch.height / 2.0 - 4.0;
            let h = lines.len() as f32 * 10.0 + 6.0;
            game.native_fill(batch, [x - 1.0, y - 1.0, width + 10.0, h + 2.0], 0xF0100010);
            game.native_fill(batch, [x, y, width + 8.0, h], 0xF0230A3C);
            game.native_fill(batch, [x + 1.0, y + 1.0, width + 6.0, h - 2.0], 0xF0100010);
            for (i, (text, color)) in lines.iter().enumerate() {
                game.native_text(batch, text, [x + 4.0, y + 4.0 + i as f32 * 10.0], *color, false);
            }
        }
        return;
    }
    if name != SMART_CHUTE && name != "create:brass_funnel" {
        return;
    }
    if !filter_box_hit(game, pos, &name) {
        return;
    }
    let flt = game.native_with_mod_block_entity(pos, |e| get_text(&e.nbt, "flt")).unwrap_or_default();
    let amount = game.native_with_mod_block_entity(pos, |e| get_int(&e.nbt, "cnt", 16)).unwrap_or(16);
    let mut lines: Vec<(String, u32)> = vec![("Filter".to_string(), 0xFFFFFFFF)];
    if flt.is_empty() {
        lines.push(("Nothing set: any item passes".to_string(), 0xFFAAAAAA));
    } else {
        lines.push((flt.replace("minecraft:", "").replace("create:", ""), 0xFFFFFF55));
    }
    lines.push((amount.to_string() + " items at a time", 0xFFAAAAAA));
    lines.push(("Click with item to set".to_string(), 0xFF55AAFF));
    lines.push(("Click with empty hand for amount".to_string(), 0xFF55AAFF));
    lines.push(("Crouch and click to remove".to_string(), 0xFF55AAFF));
    let mut width = 0.0f32;
    for (text, _) in &lines {
        width = width.max(game.native_text_width(text));
    }
    let x = batch.width / 2.0 + 12.0;
    let y = batch.height / 2.0 - 4.0;
    let h = lines.len() as f32 * 10.0 + 6.0;
    game.native_fill(batch, [x - 1.0, y - 1.0, width + 10.0, h + 2.0], 0xF0100010);
    game.native_fill(batch, [x, y, width + 8.0, h], 0xF0230A3C);
    game.native_fill(batch, [x + 1.0, y + 1.0, width + 6.0, h - 2.0], 0xF0100010);
    for (i, (text, color)) in lines.iter().enumerate() {
        game.native_text(batch, text, [x + 4.0, y + 4.0 + i as f32 * 10.0], *color, false);
    }
}

// The side of the block at `pos` the player is looking at.
fn click_face(game: &Game<'_>, pos: [i32; 3]) -> Option<[i32; 3]> {
    let (o, d) = game.aim()?;
    let lo = [f64::from(pos[0]), f64::from(pos[1]), f64::from(pos[2])];
    let mut t_in = 0.0f64;
    let mut face = [0; 3];
    for a in 0..3 {
        if d[a].abs() < 1e-9 {
            continue;
        }
        let (t0, t1) = ((lo[a] - o[a]) / d[a], (lo[a] + 1.0 - o[a]) / d[a]);
        let near = t0.min(t1);
        if near > t_in {
            t_in = near;
            face = [0; 3];
            face[a] = if d[a] > 0.0 { -1 } else { 1 };
        }
    }
    if face == [0; 3] {
        None
    } else {
        Some(face)
    }
}

fn pos_seed(name: &str) -> i32 {
    name.bytes().fold(7i32, |h, b| h.wrapping_mul(31).wrapping_add(i32::from(b)))
}

// ChuteBlock.getStateForPlacement: put against a side of a block with a chute below it (and not sneaking) the
// chute faces away from that block as a diagonal one; every other way it points down. A diagonal chute with no
// chute below and behind it turns vertical (updateChuteState), as does one placed with nothing there.
fn chute_placement(
    level: &GameLevel<'_>,
    state: BlockStateId,
    context: &PlacementContext,
    name: &str,
    answer: &mut Option<Option<BlockStateId>>,
) {
    if name == SMART_CHUTE {
        return;
    }
    let at = context.pos;
    let normal = context.face.normal();
    let is_chute = |p: BlockPos| -> bool {
        let n = level.facts.get(level.block_state(p)).name.to_string();
        is_chute_name(&n)
    };
    let mut facing = [0, -1, 0];
    if normal[1] == 0 && !context.sneaking {
        let behind = BlockPos::new(at.x - normal[0], at.y - 1, at.z - normal[2]);
        if is_chute(behind) {
            facing = normal;
        }
    }
    if let Some(s) = level.native_state_with_property(state, "facing", dir_name(facing)) {
        *answer = Some(Some(s));
    }
}

// ---- water wheels, the large water wheel, the boiler, the steam engine and the powered shaft ----
// The numbers are Creates (6.0.10): a wheel turns at 8 rpm divided by its size (1 small, 2 large) when the
// flow around it scores one way or the other; a small wheel gives 32 stress units per rpm, a large one 128.
// A steam engine on a boiler (a fluid tank with a blaze burner under it and water pumped in) turns the shaft
// beside it into a powered shaft: 16 rpm times a modifier from 1 to 4, and eff * 16384 stress units.

const LARGE_WHEEL: &str = "create:large_water_wheel";
const WHEEL_STRUCT: &str = "create:water_wheel_structure";
const LARGE_PART: &str = "create:large_water_wheel_part";
const ENGINE_BLOCK: &str = "create:steam_engine";
const ENGINE_BE: &str = "create:steam_engine_be";
const POWERED_SHAFT: &str = "create:powered_shaft";

fn norm3(v: [f64; 3]) -> [f64; 3] {
    let l = (v[0] * v[0] + v[1] * v[1] + v[2] * v[2]).sqrt();
    if l < 1.0e-9 {
        [0.0; 3]
    } else {
        [v[0] / l, v[1] / l, v[2] / l]
    }
}

// The two axes across `axis`.
fn plane_axes(axis: usize) -> (usize, usize) {
    match axis {
        0 => (1, 2),
        1 => (0, 2),
        _ => (0, 1),
    }
}

// How full a cell is with `fluid`, in ninths of a block; none when the cell holds the other fluid.
fn fluid_ninths(game: &Game<'_>, p: [i32; 3], fluid: &str) -> Option<i32> {
    let name = game.native_block(p).to_string();
    if name == fluid {
        let level: i32 = game
            .native_block_property(p, "level")
            .map(|v| v.to_string())
            .and_then(|v| v.parse().ok())
            .unwrap_or(0);
        return Some(if level == 0 || level >= 8 { 8 } else { 8 - level });
    }
    if name == "minecraft:water" || name == "minecraft:lava" {
        return None;
    }
    Some(0)
}

fn passes_fluid(game: &Game<'_>, p: [i32; 3]) -> bool {
    let name = game.native_block(p).to_string();
    is_air(&name) || name == "minecraft:water" || name == "minecraft:lava"
}

// The flow of the fluid in a cell, as the game works it out (FlowingFluid.getFlow), normalised.
fn fluid_flow(game: &Game<'_>, p: [i32; 3], fluid: &str) -> [f64; 3] {
    let own = match fluid_ninths(game, p, fluid) {
        Some(a) if a > 0 => f64::from(a) / 9.0,
        _ => return [0.0; 3],
    };
    let falling = game
        .native_block_property(p, "level")
        .and_then(|v| v.to_string().parse::<i32>().ok())
        .map_or(false, |l| l >= 8);
    let sides = [[0, 0, -1], [0, 0, 1], [-1, 0, 0], [1, 0, 0]];
    let mut v = [0.0f64; 3];
    for d in sides {
        let q = add3(p, d);
        let Some(a) = fluid_ninths(game, q, fluid) else { continue };
        let mut f1 = 0.0;
        if a == 0 {
            if passes_fluid(game, q) {
                if let Some(b) = fluid_ninths(game, [q[0], q[1] - 1, q[2]], fluid) {
                    if b > 0 {
                        f1 = own - (f64::from(b) / 9.0 - 0.888_888_9);
                    }
                }
            }
        } else {
            f1 = own - f64::from(a) / 9.0;
        }
        if f1 != 0.0 {
            v[0] += f64::from(d[0]) * f1;
            v[2] += f64::from(d[2]) * f1;
        }
    }
    if falling {
        for d in sides {
            let q = add3(p, d);
            if !passes_fluid(game, q) || !passes_fluid(game, [q[0], q[1] + 1, q[2]]) {
                v = norm3(v);
                v[1] -= 6.0;
                break;
            }
        }
    }
    norm3(v)
}

// The cells a wheel looks at for a current: the four beside a small one; for a large one the twelve around its
// 3x3 body.
fn wheel_offsets(axis: usize, large: bool) -> Vec<[i32; 3]> {
    let mut out = Vec::new();
    for a in 0..3 {
        if a == axis {
            continue;
        }
        for s in [-1, 1] {
            let mut d = [0; 3];
            d[a] = s;
            if !large {
                out.push(d);
                continue;
            }
            let mut far = [0; 3];
            far[a] = 2 * s;
            out.push(far);
            for b in 0..3 {
                if b == axis || b == a {
                    continue;
                }
                for t in [-1, 1] {
                    let mut e = far;
                    e[b] = t;
                    out.push(e);
                }
            }
        }
    }
    out
}

// A vector turned a quarter about an axis (VecHelper.rotate by 90 degrees).
fn rot90(v: [f64; 3], axis: usize) -> [f64; 3] {
    match axis {
        0 => [v[0], -v[2], v[1]],
        1 => [v[2], v[1], -v[0]],
        _ => [-v[1], v[0], v[2]],
    }
}

// Each cell whose current pushes along the wheel adds one, against it takes one.
fn wheel_score(game: &Game<'_>, pos: [i32; 3], axis: usize, large: bool) -> i32 {
    let mut score = 0;
    for off in wheel_offsets(axis, large) {
        let p = add3(pos, off);
        let mut flow = [0.0f64; 3];
        for fluid in ["minecraft:water", "minecraft:lava"] {
            if fluid_ninths(game, p, fluid).map_or(false, |a| a > 0) {
                flow = fluid_flow(game, p, fluid);
                break;
            }
        }
        flow[axis] = 0.0;
        if flow == [0.0; 3] {
            continue;
        }
        let flow = norm3(flow);
        let normal = norm3([f64::from(off[0]), f64::from(off[1]), f64::from(off[2])]);
        let r = rot90(normal, axis);
        let dot = flow[0] * r[0] + flow[1] * r[1] + flow[2] * r[2];
        if dot.abs() > 0.5 {
            score += if dot > 0.0 { 1 } else { -1 };
        }
    }
    score
}

fn wheel_rpm(game: &Game<'_>, pos: [i32; 3], me: &Node) -> f32 {
    let large = me.kind == Kind::LargeWheel;
    let size = if large { 2 } else { 1 };
    (wheel_score(game, pos, me.axis, large).clamp(-1, 1) * 8 / size) as f32
}

// ---- the large water wheel: a controller with eight structure blocks round it ----

fn large_ring(pos: [i32; 3], axis: usize) -> Vec<[i32; 3]> {
    let (a, b) = plane_axes(axis);
    let mut v = Vec::new();
    for i in -1..=1 {
        for j in -1..=1 {
            if i == 0 && j == 0 {
                continue;
            }
            let mut p = pos;
            p[a] += i;
            p[b] += j;
            v.push(p);
        }
    }
    v
}

fn large_axis(game: &Game<'_>, pos: [i32; 3]) -> Option<usize> {
    game.native_block_property(pos, "facing").and_then(|v| parse_dir(&v.to_string())).map(axis_of)
}

fn large_clear(game: &mut Game<'_>, pos: [i32; 3], axis: usize) {
    let dim = game.dim.id().to_string();
    for c in large_ring(pos, axis) {
        if game.native_block(c) == WHEEL_STRUCT {
            game.native_set_block(&dim, c, BlockStateId(0), 3);
        }
    }
}

fn drop_large(game: &mut Game<'_>, pos: [i32; 3]) {
    let at = [f64::from(pos[0]) + 0.5, f64::from(pos[1]) + 0.5, f64::from(pos[2]) + 0.5];
    game.spawn_item(stack_of(LARGE_WHEEL, 1), at, [0.0, 0.1, 0.0], 10);
}

// The controller fills the eight cells round it with structure blocks; with no room it gives the wheel back.
fn large_tick(game: &mut Game<'_>, pos: [i32; 3], axis: usize) {
    if game.serving.is_none() && game.options.dedicated.is_none() {
        return;
    }
    if (game.ticks as i64 + i64::from(pos[0]) + i64::from(pos[2])).rem_euclid(5) != 0 {
        return;
    }
    let ring = large_ring(pos, axis);
    let dim = game.dim.id().to_string();
    let mut blocked = false;
    for c in ring.iter() {
        let name = game.native_block(*c).to_string();
        if name == WHEEL_STRUCT || is_air(&name) || name == "minecraft:water" || name == "minecraft:lava" {
            continue;
        }
        blocked = true;
    }
    if blocked {
        large_clear(game, pos, axis);
        game.native_set_block(&dim, pos, BlockStateId(0), 3);
        drop_large(game, pos);
        say(game, "Create: clear the blocks round the large water wheel to place it");
        return;
    }
    let Some(state) = game.pack.assets.registry.default_state(WHEEL_STRUCT) else { return };
    for c in ring {
        if game.native_block(c) != WHEEL_STRUCT {
            game.native_set_block(&dim, c, state, 3);
        }
    }
}

// A structure block was broken: the wheel it belongs to goes with it.
fn large_struct_broken(game: &mut Game<'_>, pos: [i32; 3]) {
    let dim = game.dim.id().to_string();
    for axis in 0..3 {
        let (a, b) = plane_axes(axis);
        for i in -1..=1 {
            for j in -1..=1 {
                if i == 0 && j == 0 {
                    continue;
                }
                let mut q = pos;
                q[a] += i;
                q[b] += j;
                let found = game.native_block(q) == LARGE_WHEEL && large_axis(game, q) == Some(axis);
                if found {
                    large_clear(game, q, axis);
                    game.native_set_block(&dim, q, BlockStateId(0), 3);
                    drop_large(game, q);
                    return;
                }
            }
        }
    }
}

// The wheel is drawn in four pieces (a model cannot reach past 16 pixels outside its block), each moved back
// into place here, and turned about its axis; its shafts turn with it.
fn large_wheel_submit(game: &Game<'_>, pos: [i32; 3], state: BlockStateId, entity: &ModBlockEntity, draw: &mut BlockEntityDraw) {
    let Some(value) = game.native_block_state_property(state, "facing") else { return };
    let Some(axis) = parse_dir(&value.to_string()).map(axis_of) else { return };
    let speed = f64::from(get_f32(&entity.nbt, "speed"));
    let degrees = spin_degrees(pos, axis, speed, draw);
    let centre = [0.5f32, 0.5, 0.5];
    draw.push();
    match axis {
        0 => draw.rotate_about([0.0, 0.0, 1.0], -90.0, centre),
        2 => draw.rotate_about([1.0, 0.0, 0.0], 90.0, centre),
        _ => {}
    }
    draw.rotate_about([0.0, 1.0, 0.0], degrees, centre);
    let pieces: [(&str, [f32; 3]); 4] = [
        ("q0", [-1.0, 0.0, -1.0]),
        ("q1", [-1.0, 0.0, 1.0]),
        ("q2", [1.0, 0.0, -1.0]),
        ("q3", [1.0, 0.0, 1.0]),
    ];
    for (quad, shift) in pieces {
        draw.push();
        draw.translate(shift);
        game.native_draw_block(draw, LARGE_PART, &[("quad", quad)]);
        draw.pop();
    }
    draw.pop();
    for sgn in [-1, 1] {
        let mut d = [0; 3];
        d[axis] = sgn;
        let mut about = [0.0f32; 3];
        about[axis] = 1.0;
        draw.push();
        draw.rotate_about(about, degrees, centre);
        game.native_draw_block(draw, "create:motor_shaft_part", &[("facing", dir_name(d))]);
        draw.pop();
    }
    if speed == 0.0 {
        draw.keep();
    }
}

// ---- the powered shaft ----

static POWERED_CAP: Mutex<Option<HashMap<[i32; 3], i32>>> = Mutex::new(None);

fn powered_cap_set(pos: [i32; 3], cap: i32) {
    if let Ok(mut g) = POWERED_CAP.lock() {
        g.get_or_insert_with(HashMap::new).insert(pos, cap);
    }
}

fn powered_cap(pos: [i32; 3]) -> i32 {
    match POWERED_CAP.lock() {
        Ok(g) => g.as_ref().and_then(|m| m.get(&pos).copied()).unwrap_or(0),
        Err(_) => 0,
    }
}

// The engine writes its efficiency and the turning direction into the shaft every tick; if it stops for a
// while (broken, or its boiler gone) the shaft is no longer powered.
fn powered_target(game: &Game<'_>, pos: [i32; 3], nbt: &Compound) -> f32 {
    let eff = get_f32(nbt, "eff");
    let until = get_int(nbt, "until", 0);
    if until.wrapping_sub(game.ticks as i32) <= 0 || eff <= 0.0 {
        powered_cap_set(pos, 0);
        return 0.0;
    }
    let dir = if get_int(nbt, "pdir", 1) >= 0 { 1 } else { -1 };
    let modifier = 1 + if eff >= 1.0 { 3 } else { ((eff * 4.0).floor() as i32).min(2) };
    powered_cap_set(pos, (eff * 16384.0) as i32);
    (dir * 16 * modifier) as f32
}

// A powered shaft with no engine behind it turns back into a plain shaft.
fn unpower(game: &mut Game<'_>, pos: [i32; 3]) {
    let axis = game.native_block_property(pos, "axis").map(|v| v.to_string()).unwrap_or_else(|| "x".to_string());
    let dim = game.dim.id().to_string();
    if let Some(st) = game.pack.assets.registry.default_state("create:shaft") {
        game.native_set_block(&dim, pos, st, 3);
        game.native_set_block_property(pos, "axis", axis.as_str());
    }
}

// ---- the boiler: the water pumped into it and the engines on it ----

struct Boiler {
    gathered: i32,
    samples: [f32; 10],
    idx: usize,
    wait: i32,
    supply: f32,
    last: i64,
    engines: Vec<([i32; 3], i64)>,
}

static BOILERS: Mutex<Option<HashMap<[i32; 3], Boiler>>> = Mutex::new(None);

// Water pumped into a boiler with engines on it is used up as steam: it counts towards the supply and is gone.
fn boiler_water(now: i64, key: [i32; 3], amount: i32) -> bool {
    let Ok(mut g) = BOILERS.lock() else { return false };
    let Some(map) = g.as_mut() else { return false };
    let Some(b) = map.get_mut(&key) else { return false };
    if !b.engines.iter().any(|e| now - e.1 < 30) {
        return false;
    }
    b.gathered += amount;
    true
}

// An engine reports in every tick; the supply is sampled over five ticks, ten samples, and the best counts.
fn boiler_beat(now: i64, key: [i32; 3], engine: [i32; 3], report: bool) -> (f32, i32) {
    let Ok(mut g) = BOILERS.lock() else { return (0.0, 1) };
    let map = g.get_or_insert_with(HashMap::new);
    let b = map.entry(key).or_insert_with(|| Boiler {
        gathered: 0,
        samples: [0.0; 10],
        idx: 0,
        wait: 5,
        supply: 0.0,
        last: -1,
        engines: Vec::new(),
    });
    if report {
        match b.engines.iter_mut().find(|e| e.0 == engine) {
            Some(e) => e.1 = now,
            None => b.engines.push((engine, now)),
        }
    }
    b.engines.retain(|e| now - e.1 < 30);
    if b.last != now {
        b.last = now;
        b.wait -= 1;
        if b.wait <= 0 {
            b.wait = 5;
            let s = b.gathered as f32 / 5.0;
            b.samples[b.idx] = s;
            if s > b.supply {
                b.supply = s;
            }
            b.idx = (b.idx + 1) % 10;
            b.gathered = 0;
            if b.idx == 0 {
                b.supply = b.samples.iter().cloned().fold(0.0, f32::max);
            }
        }
    }
    (b.supply, (b.engines.len() as i32).max(1))
}

// What heats a boiler: the cells under its bottom layer. A blaze burner gives 1 (burning) or 2 (superheated),
// a resting one and a fire, lava or magma only keep it warm (passive).
fn boiler_heat(game: &mut Game<'_>, pool: &Pool) -> (i32, bool) {
    let low = pool.cells.iter().map(|c| c[1]).min().unwrap_or(0);
    let mut active = 0;
    let mut passive = false;
    for c in pool.cells.iter().filter(|c| c[1] == low) {
        let below = [c[0], c[1] - 1, c[2]];
        let name = game.native_block(below).to_string();
        let heat = match name.as_str() {
            BURNER_BLOCK => {
                let (fuel, sup) = game
                    .native_with_mod_block_entity(below, |e| (get_int(&e.nbt, "fuel", 0), get_int(&e.nbt, "sup", 0)))
                    .unwrap_or((0, 0));
                if fuel > 0 {
                    if sup == 1 {
                        2
                    } else {
                        1
                    }
                } else {
                    0
                }
            }
            "minecraft:magma_block" | "minecraft:lava" | "minecraft:campfire" | "minecraft:soul_campfire" | "minecraft:fire" | "minecraft:soul_fire" => 0,
            _ => -1,
        };
        if heat == 0 {
            passive = true;
        } else if heat > 0 {
            active += heat;
        }
    }
    (active, passive && active == 0)
}

// BoilerData.getEngineEfficiency.
fn boiler_eff(game: &mut Game<'_>, pool: &Pool, supply: f32, engines: i32) -> f32 {
    let size = pool.cells.len() as i32;
    let (active, passive) = boiler_heat(game, pool);
    let max_size = (size / 4).min(18);
    let max_water = ((supply.ceil() as i32) / 10).min(18);
    if passive && max_size > 0 && max_water > 0 {
        return 0.125 / engines as f32;
    }
    if active == 0 {
        return 0.0;
    }
    let actual = active.min(max_water.min(max_size));
    if engines <= actual {
        1.0
    } else {
        actual as f32 / engines as f32
    }
}

// ---- the steam engine ----

// (the direction it is attached along, its facing property).
fn engine_dirs(game: &Game<'_>, pos: [i32; 3]) -> Option<([i32; 3], [i32; 3])> {
    let face = game.native_block_property(pos, "face")?.to_string();
    let facing = parse_dir(&game.native_block_property(pos, "facing")?.to_string())?;
    let fd = match face.as_str() {
        "floor" => [0, 1, 0],
        "ceiling" => [0, -1, 0],
        _ => facing,
    };
    Some((fd, facing))
}

fn engine_dirs_of(game: &Game<'_>, state: BlockStateId) -> Option<([i32; 3], [i32; 3])> {
    let face = game.native_block_state_property(state, "face")?.to_string();
    let facing = parse_dir(&game.native_block_state_property(state, "facing")?.to_string())?;
    let fd = match face.as_str() {
        "floor" => [0, 1, 0],
        "ceiling" => [0, -1, 0],
        _ => facing,
    };
    Some((fd, facing))
}

// One tick of an engine: it finds the boiler behind it and the shaft two cells out, turns that shaft into a
// powered shaft and hands it the boiler efficiency. True when what the picture needs changed.
fn engine_tick(game: &mut Game<'_>, pos: [i32; 3], nbt: &mut Compound) -> bool {
    if game.serving.is_none() && game.options.dedicated.is_none() {
        return false;
    }
    let Some((fd, facing)) = engine_dirs(game, pos) else { return false };
    let tank = [pos[0] - fd[0], pos[1] - fd[1], pos[2] - fd[2]];
    let shaft = [pos[0] + 2 * fd[0], pos[1] + 2 * fd[1], pos[2] + 2 * fd[2]];
    let now = game.ticks as i64;
    let old_sp = get_f32(nbt, "sp");
    let old_eff = get_f32(nbt, "eff");
    let sname = game.native_block(shaft).to_string();
    let shaft_axis = game.native_block_property(shaft, "axis").and_then(|v| parse_axis(&v.to_string()));
    let shaft_ok = (sname == "create:shaft" || sname == POWERED_SHAFT) && shaft_axis.map_or(false, |a| a != axis_of(fd));
    if game.native_block(tank) != TANK {
        // nothing to stand on: like Create it does not survive, and drops as an item
        let gone = get_int(nbt, "orph", 0) + 1;
        put_int(nbt, "orph", gone);
        if gone > 20 {
            let dim = game.dim.id().to_string();
            game.native_set_block(&dim, pos, BlockStateId(0), 3);
            let at = [f64::from(pos[0]) + 0.5, f64::from(pos[1]) + 0.5, f64::from(pos[2]) + 0.5];
            game.spawn_item(stack_of(ENGINE_BLOCK, 1), at, [0.0, 0.1, 0.0], 10);
            return false;
        }
    } else {
        put_int(nbt, "orph", 0);
    }
    if game.native_block(tank) != TANK || !shaft_ok {
        put_f32(nbt, "eff", 0.0);
        put_f32(nbt, "sp", 0.0);
        return old_sp != 0.0 || old_eff != 0.0;
    }
    if sname == "create:shaft" {
        let dim = game.dim.id().to_string();
        if let Some(st) = game.pack.assets.registry.default_state(POWERED_SHAFT) {
            game.native_set_block(&dim, shaft, st, 3);
            if let Some(a) = shaft_axis {
                game.native_set_block_property(shaft, "axis", axis_char(a));
            }
        }
    }
    let due = (now + i64::from(pos[0]) * 3 + i64::from(pos[2])).rem_euclid(10) == 0 || get_int(nbt, "bk", 0) == 0;
    let mut key = [get_int(nbt, "bx", 0), get_int(nbt, "by", 0), get_int(nbt, "bz", 0)];
    if due {
        let pool = pool_of(game, tank);
        key = pool.cells[0];
        let (supply, engines) = boiler_beat(now, key, pos, true);
        let eff = boiler_eff(game, &pool, supply, engines).clamp(0.0, 1.0);
        put_int(nbt, "bk", 1);
        put_int(nbt, "bx", key[0]);
        put_int(nbt, "by", key[1]);
        put_int(nbt, "bz", key[2]);
        put_f32(nbt, "eff", eff);
        put_f32(nbt, "sup", supply);
        put_int(nbt, "eng", engines);
    } else {
        boiler_beat(now, key, pos, false);
    }
    let eff = get_f32(nbt, "eff");
    // the way the shaft is pushed: along the engine, flipped for a shaft along z, and by the scroll option
    let mut dir = if shaft_axis == Some(1) {
        1
    } else {
        let d = if axis_of(fd) == 1 { facing } else { fd };
        if d[axis_of(d)] > 0 {
            1
        } else {
            -1
        }
    };
    if shaft_axis == Some(2) {
        dir = -dir;
    }
    if get_int(nbt, "rev", 0) == 1 {
        dir = -dir;
    }
    let until = (now as i32).wrapping_add(40);
    let _ = game.native_with_mod_block_entity(shaft, move |e| {
        if e.id == BE_ID {
            put_f32(&mut e.nbt, "eff", eff);
            put_int(&mut e.nbt, "pdir", dir);
            put_int(&mut e.nbt, "until", until);
        }
    });
    let sp = read_neighbour(game, shaft).map(|r| r.speed).unwrap_or(0.0);
    put_f32(nbt, "sp", sp);
    sp != old_sp || eff != old_eff
}

// The engine is gone: its shaft stops being powered.
fn engine_removed(game: &mut Game<'_>, pos: [i32; 3], state: BlockStateId) {
    let Some((fd, _)) = engine_dirs_of(game, state) else { return };
    let shaft = [pos[0] + 2 * fd[0], pos[1] + 2 * fd[1], pos[2] + 2 * fd[2]];
    if game.native_block(shaft) == POWERED_SHAFT {
        unpower(game, shaft);
    }
}

fn engine_info(game: &mut Game<'_>, pos: [i32; 3]) {
    let info = game.native_with_mod_block_entity(pos, |e| {
        (get_f32(&e.nbt, "eff"), get_f32(&e.nbt, "sp"), get_f32(&e.nbt, "sup"), get_int(&e.nbt, "eng", 1))
    });
    let Some((eff, sp, sup, eng)) = info else { return };
    let s = sect();
    let line = s.clone()
        + "7Steam Engine: "
        + &s
        + "f"
        + &((eff * 100.0).round() as i32).to_string()
        + "% "
        + &s
        + "7| "
        + &s
        + "f"
        + &(sp.round() as i32).to_string()
        + " RPM "
        + &s
        + "7| boiler water "
        + &s
        + "f"
        + &((sup * 10.0).round() / 10.0).to_string()
        + " mB/t "
        + &s
        + "7| engines on it "
        + &s
        + "f"
        + &eng.to_string();
    game.native_chat(&line);
}

// The way Create turns the engine parts to the engine: about the block centre, by the horizontal angle of the
// attached direction (a model faces south; east is 90 and west 270 because Create flips the angle on the x axis), then 90 more than its vertical angle, and a quarter more when the shaft runs the other way.
fn engine_orient(draw: &mut BlockEntityDraw, fd: [i32; 3], roll: bool) {
    let c = [0.5f32, 0.5, 0.5];
    let yaw = match fd {
        [1, 0, 0] => 90.0,
        [0, 0, -1] => 180.0,
        [-1, 0, 0] => 270.0,
        _ => 0.0,
    };
    let vert = match fd {
        [0, 1, 0] => -90.0,
        [0, -1, 0] => 90.0,
        _ => 0.0,
    };
    draw.rotate_about([0.0, 1.0, 0.0], yaw, c);
    draw.rotate_about([1.0, 0.0, 0.0], vert + 90.0, c);
    if roll {
        draw.rotate_about([0.0, 1.0, 0.0], -90.0, c);
    }
}

// SteamEngineRenderer: a crank on the shaft drives the piston through a connecting rod 0.875 long; the crank
// is 0.375 long. The piston slides by the distance below, the linkage swings with the rod, the connector turns
// with the shaft. Nothing moves until a shaft stands two cells out of the engine, across its direction.
fn engine_submit(game: &Game<'_>, pos: [i32; 3], state: BlockStateId, entity: &ModBlockEntity, draw: &mut BlockEntityDraw) {
    let Some((fd, _)) = engine_dirs_of(game, state) else { return };
    let shaft = [pos[0] + 2 * fd[0], pos[1] + 2 * fd[1], pos[2] + 2 * fd[2]];
    let sname = game.native_block(shaft).to_string();
    if sname != "create:shaft" && sname != POWERED_SHAFT {
        return;
    }
    let Some(saxis) = game.native_block_property(shaft, "axis").and_then(|v| parse_axis(&v.to_string())) else { return };
    let fa = axis_of(fd);
    if saxis == fa {
        return;
    }
    let speed = f64::from(get_f32(&entity.nbt, "sp"));
    let mut deg = f64::from(spin_degrees(shaft, saxis, speed, draw));
    if saxis != 1 && ((fa == 0) ^ (fd[fa] > 0)) {
        deg = -deg;
    }
    if saxis == 0 && fd == [0, -1, 0] {
        deg = -deg;
    }
    let a = deg.to_radians() as f32;
    let sine = 0.375 * a.sin();
    let rod = (0.875f32 * 0.875 - 0.375 * 0.375 * a.cos() * a.cos()).sqrt();
    let distance = sine - rod;
    let swing = (rod / 0.875).clamp(-1.0, 1.0).acos() * if a.cos() >= 0.0 { 1.0 } else { -1.0 };
    let roll = (fa != 1 && saxis == 1) || (fa == 1 && saxis == 2);
    draw.push();
    engine_orient(draw, fd, roll);
    draw.translate([0.0, distance + 1.25, 0.0]);
    game.native_draw_block(draw, "create:steam_engine_piston_part", &[]);
    draw.pop();
    draw.push();
    engine_orient(draw, fd, roll);
    draw.translate([0.0, 1.0, 0.0]);
    draw.translate([0.0, distance + 1.25, 0.0]);
    draw.translate([0.0, 0.25, 0.5]);
    draw.rotate_about([1.0, 0.0, 0.0], swing.to_degrees(), [0.0, 0.0, 0.0]);
    draw.translate([0.0, -0.25, -0.5]);
    game.native_draw_block(draw, "create:steam_engine_linkage_part", &[]);
    draw.pop();
    draw.push();
    engine_orient(draw, fd, roll);
    draw.translate([0.0, 2.0, 0.0]);
    draw.rotate_about([1.0, 0.0, 0.0], (-(a + std::f32::consts::FRAC_PI_2)).to_degrees(), [0.5, 0.5, 0.5]);
    game.native_draw_block(draw, "create:steam_engine_connector_part", &[]);
    draw.pop();
    if speed == 0.0 {
        draw.keep();
    }
}

// ---- the mechanical arm ----
// As in Java (ArmBlockEntity, ArmAngleTarget, ArmRenderer of the jar): you select blocks with the arm item (a right-click
// makes it an input, again an output, again takes it away; as many of each as you like), place the arm, and it takes stacks
// from the inputs and puts them into the outputs. It moves between points at min(256, rpm) / 1024 of the way a tick, rests
// (takes nothing new) when powered by redstone, and has three modes (round robin, forced round robin, prefer first) that an
// empty hand switches. Inputs and outputs are two lists tried in order as Java does (searchForItem, searchForDestination):
// an input is chosen when one of its slots holds something an output can take, and the arm takes as much as the outputs can
// take (getDistributableAmount); what an output does not take stays in the claw and goes to the next output. Points: chests,
// barrels and containers of mods, depots, belts, basins, millstones, funnels, saws and crushing wheels (the other kinds of
// points of Java are not here, and there is no deployer in this port).
const ARM_BLOCK: &str = "create:mechanical_arm";
const ARM_RANGE: f64 = 5.0;
const ARM_MAX_POINTS: usize = 16;
const ARM_SEARCH_IN: i32 = 0;
const ARM_TO_IN: i32 = 1;
const ARM_SEARCH_OUT: i32 = 2;
const ARM_TO_OUT: i32 = 3;
static ARM_SEL: Mutex<Option<Vec<(String, [i32; 3], bool)>>> = Mutex::new(None);

#[derive(Clone, Copy, PartialEq)]
enum PointKind {
    Inv,
    Depot,
    Belt,
    Basin,
    Millstone,
    Funnel,
    Saw,
    CrushWheel,
}

// The points as text: x,y,z,mode;...  (mode 1 is an output)
fn arm_points(nbt: &Compound) -> Vec<([i32; 3], bool)> {
    let mut out = Vec::new();
    for part in get_text(nbt, "pts").split(';') {
        let n: Vec<i32> = part.split(',').filter_map(|s| s.parse::<i32>().ok()).collect();
        if n.len() == 4 {
            out.push(([n[0], n[1], n[2]], n[3] == 1));
        }
    }
    out
}

fn arm_points_encode(list: &[([i32; 3], bool)]) -> String {
    let mut text = String::new();
    for (i, (p, out)) in list.iter().enumerate() {
        if i > 0 {
            text.push(';');
        }
        text.push_str(&p[0].to_string());
        text.push(',');
        text.push_str(&p[1].to_string());
        text.push(',');
        text.push_str(&p[2].to_string());
        text.push(',');
        text.push_str(if *out { "1" } else { "0" });
    }
    text
}


// The gap between a crushing wheel and its partner and the wheel on the low side of it, where the crusher keeps its work.
fn crush_gap(game: &Game<'_>, w: [i32; 3]) -> Option<([i32; 3], [i32; 3])> {
    for a in [0usize, 2usize] {
        for d in [-1i32, 1i32] {
            let mut gap = w;
            gap[a] += d;
            let mut far = gap;
            far[a] += d;
            if game.native_block(far) == "create:crushing_wheel" {
                let mut lo = gap;
                lo[a] -= 1;
                return Some((gap, lo));
            }
        }
    }
    None
}

// What a funnel sits on, when it is not powered.
fn funnel_behind(game: &mut Game<'_>, p: [i32; 3]) -> Option<([i32; 3], [i32; 3])> {
    let facing = game.native_block_property(p, "facing").and_then(|v| parse_dir(&v))?;
    let dim = game.dim.id().to_string();
    if game.native_neighbor_signal(&dim, p) > 0 {
        return None;
    }
    Some(([p[0] - facing[0], p[1] - facing[1], p[2] - facing[2]], facing))
}

// What the arm can work with at a block.
fn arm_point_kind(game: &Game<'_>, p: [i32; 3]) -> Option<PointKind> {
    use horizon_client::containers::BlockEntity;
    let name = game.native_block(p);
    if name == DEPOT_BLOCK {
        return Some(PointKind::Depot);
    }
    if name == "create:belt" {
        return Some(PointKind::Belt);
    }
    if name == BASIN_BLOCK {
        return Some(PointKind::Basin);
    }
    if name == "create:millstone" {
        return Some(PointKind::Millstone);
    }
    // a funnel that puts into what it sits on (not one that pulls out of it)
    if funnel_brass(&name).is_some() {
        let pulling_out = game.native_block_property(p, "unloading").map(|v| v == "true").unwrap_or(false);
        return if pulling_out { None } else { Some(PointKind::Funnel) };
    }
    // a saw that faces up and turns
    if name == "create:mechanical_saw" {
        let up = game.native_block_property(p, "facing").map(|v| v == "up").unwrap_or(false);
        return if up { Some(PointKind::Saw) } else { None };
    }
    // a pair of crushing wheels with a gap between them
    if name == "create:crushing_wheel" {
        return crush_gap(game, p).map(|_| PointKind::CrushWheel);
    }
    if name == ARM_BLOCK {
        return None;
    }
    match game.world.block_entities.get(&(p[0], p[1], p[2]))? {
        BlockEntity::Chest(_) => Some(PointKind::Inv),
        BlockEntity::Mod(m) if !m.items.is_empty() => Some(PointKind::Inv),
        _ => None,
    }
}

fn same_stack(a: &ItemStack, b: &ItemStack) -> bool {
    a.item == b.item && a.damage == b.damage && a.extra == b.extra
}

// Runs `f` on the slots of a chest, a barrel or a container of a mod.
fn inv_slots<R>(game: &mut Game<'_>, p: [i32; 3], f: impl FnOnce(&mut Vec<Option<ItemStack>>) -> R) -> Option<R> {
    use horizon_client::containers::BlockEntity;
    let key = (p[0], p[1], p[2]);
    let r = match game.world.block_entities.get_mut(&key)? {
        BlockEntity::Chest(items) => f(items),
        BlockEntity::Mod(m) => f(&mut m.items),
        _ => return None,
    };
    game.world.modified.insert((p[0] >> 4, p[2] >> 4));
    Some(r)
}

// How many of a stack the slots can take.
fn slots_room(items: &[Option<ItemStack>], st: &ItemStack) -> u32 {
    let mut room = 0;
    for slot in items {
        match slot {
            Some(have) if same_stack(have, st) && have.count < 64 => room += 64 - have.count,
            None => room += 64,
            _ => {}
        }
    }
    room
}

// The slots of a point as copies, in the order the arm looks at them (an empty slot is None).
fn point_slots(game: &mut Game<'_>, kind: PointKind, p: [i32; 3]) -> Vec<Option<ItemStack>> {
    match kind {
        PointKind::Inv => inv_slots(game, p, |v| v.clone()).unwrap_or_default(),
        PointKind::Depot => game
            .native_with_mod_block_entity(p, |e| depot_list(&e.nbt).into_iter().map(|(n, c)| Some(stack_of(&n, c))).collect())
            .unwrap_or_default(),
        PointKind::Belt => game
            .native_with_mod_block_entity(p, |e| belt_items(&e.nbt).into_iter().map(|b| Some(stack_of(&b.item, b.count))).collect())
            .unwrap_or_default(),
        // the arm takes only what the basin has finished, as the item handler of a basin lets it
        PointKind::Basin => game
            .native_with_mod_block_entity(p, |e| bag_read(&e.nbt, "out").into_iter().map(|(n, c)| Some(stack_of(&n, c))).collect())
            .unwrap_or_default(),
        // a millstone gives what it has ground
        PointKind::Millstone => game
            .native_with_mod_block_entity(p, |e| pair_list(&e.nbt, "mo").into_iter().map(|(n, c)| Some(stack_of(&n, c))).collect())
            .unwrap_or_default(),
        // a saw gives what it has cut
        PointKind::Saw => game
            .native_with_mod_block_entity(p, |e| pair_list(&e.nbt, "so").into_iter().map(|(n, c)| Some(stack_of(&n, c))).collect())
            .unwrap_or_default(),
        // funnels and crushing wheels only take
        PointKind::Funnel | PointKind::CrushWheel => Vec::new(),
    }
}

// Takes `amount` out of one slot of a point (up to what the slot holds).
fn point_extract_slot(game: &mut Game<'_>, kind: PointKind, p: [i32; 3], slot: usize, amount: u32) -> Option<ItemStack> {
    match kind {
        PointKind::Inv => inv_slots(game, p, |v| {
            let have = v.get_mut(slot)?.as_mut()?;
            let take = have.count.min(amount);
            let mut out = have.clone();
            out.count = take;
            if have.count > take {
                have.count -= take;
            } else {
                v[slot] = None;
            }
            Some(out)
        })
        .flatten(),
        PointKind::Depot => {
            let got = game
                .native_with_mod_block_entity(p, |e| {
                    let mut list = depot_list(&e.nbt);
                    if slot >= list.len() {
                        return None;
                    }
                    let take = list[slot].1.min(amount);
                    let name = list[slot].0.clone();
                    if list[slot].1 > take {
                        list[slot].1 -= take;
                    } else {
                        list.remove(slot);
                    }
                    depot_store(&mut e.nbt, &list);
                    Some((name, take))
                })
                .flatten();
            if got.is_some() {
                game.native_block_entity_sync(p);
            }
            got.map(|(n, c)| stack_of(&n, c))
        }
        PointKind::Belt => {
            let got = game
                .native_with_mod_block_entity(p, |e| {
                    let mut v = belt_items(&e.nbt);
                    if slot >= v.len() {
                        return None;
                    }
                    let take = v[slot].count.min(amount);
                    let name = v[slot].item.clone();
                    if v[slot].count > take {
                        v[slot].count -= take;
                    } else {
                        v.remove(slot);
                    }
                    belt_store(&mut e.nbt, &v);
                    Some((name, take))
                })
                .flatten();
            if got.is_some() {
                game.native_block_entity_sync(p);
            }
            got.map(|(n, c)| stack_of(&n, c))
        }
        PointKind::Funnel | PointKind::CrushWheel => None,
        PointKind::Saw => {
            let got = game
                .native_with_mod_block_entity(p, |e| {
                    let mut out = pair_list(&e.nbt, "so");
                    if slot >= out.len() {
                        return None;
                    }
                    let take = out[slot].1.min(amount);
                    let name = out[slot].0.clone();
                    if out[slot].1 > take {
                        out[slot].1 -= take;
                    } else {
                        out.remove(slot);
                    }
                    pair_store(&mut e.nbt, "so", &out);
                    Some((name, take))
                })
                .flatten();
            if got.is_some() {
                game.native_block_entity_sync(p);
            }
            got.map(|(n, c)| stack_of(&n, c))
        }
        PointKind::Millstone => {
            let got = game
                .native_with_mod_block_entity(p, |e| {
                    let mut out = pair_list(&e.nbt, "mo");
                    if slot >= out.len() {
                        return None;
                    }
                    let take = out[slot].1.min(amount);
                    let name = out[slot].0.clone();
                    if out[slot].1 > take {
                        out[slot].1 -= take;
                    } else {
                        out.remove(slot);
                    }
                    pair_store(&mut e.nbt, "mo", &out);
                    Some((name, take))
                })
                .flatten();
            if got.is_some() {
                game.native_block_entity_sync(p);
            }
            got.map(|(n, c)| stack_of(&n, c))
        }
        PointKind::Basin => {
            let got = game
                .native_with_mod_block_entity(p, |e| {
                    let mut out = bag_read(&e.nbt, "out");
                    if slot >= out.len() {
                        return None;
                    }
                    let take = out[slot].1.min(amount);
                    let name = out[slot].0.clone();
                    if out[slot].1 > take {
                        out[slot].1 -= take;
                    } else {
                        out.remove(slot);
                    }
                    bag_write(&mut e.nbt, "out", &out);
                    Some((name, take))
                })
                .flatten();
            if got.is_some() {
                game.native_block_entity_sync(p);
            }
            got.map(|(n, c)| stack_of(&n, c))
        }
    }
}

// How many of a stack a point can take.
fn point_room(game: &mut Game<'_>, kind: PointKind, p: [i32; 3], st: &ItemStack) -> u32 {
    match kind {
        PointKind::Inv => inv_slots(game, p, |v| slots_room(v, st)).unwrap_or(0),
        PointKind::Depot => {
            let name = st.item.to_string();
            let count = st.count;
            game.native_with_mod_block_entity(p, move |e| {
                let mut trial = depot_list(&e.nbt);
                stacks_add(&mut trial, &name, count, DEPOT_SLOTS)
            })
            .unwrap_or(0)
        }
        PointKind::Belt => {
            let free = game
                .native_with_mod_block_entity(p, |e| belt_items(&e.nbt).iter().all(|b| (b.p - 0.5).abs() > 0.3))
                .unwrap_or(false);
            if free {
                st.count.min(1)
            } else {
                0
            }
        }
        PointKind::Basin => {
            let name = st.item.to_string();
            let count = st.count;
            game.native_with_mod_block_entity(p, move |e| {
                let mut trial = bag_read(&e.nbt, "in");
                bag_add(&mut trial, &name, count)
            })
            .unwrap_or(0)
        }
        PointKind::Funnel => {
            // what the funnel sits on decides
            let Some((behind, _)) = funnel_behind(game, p) else { return 0 };
            match arm_point_kind(game, behind) {
                Some(PointKind::Funnel) | None => st.count,
                Some(k) => point_room(game, k, behind, st),
            }
        }
        PointKind::Saw => {
            // a saw takes a stack when it has nothing on it
            let free = game
                .native_with_mod_block_entity(p, |e| pair_list(&e.nbt, "si").is_empty() && pair_list(&e.nbt, "so").is_empty())
                .unwrap_or(false);
            if free {
                st.count
            } else {
                0
            }
        }
        PointKind::CrushWheel => {
            // a pair of wheels takes a stack that has a crushing recipe, when it is empty
            let name = st.item.to_string();
            let Some((_, lo)) = crush_gap(game, p) else { return 0 };
            if recipe_for(game, "create:crushing", &name).is_none() {
                return 0;
            }
            let free = game.native_with_mod_block_entity(lo, |e| triple_list(&e.nbt, "cq").is_empty()).unwrap_or(false);
            if free {
                st.count
            } else {
                0
            }
        }
        PointKind::Millstone => {
            // only what it can mill goes in, one kind at a time, 64 at most
            let name = st.item.to_string();
            if recipe_for(game, "create:milling", &name).is_none() {
                return 0;
            }
            let count = st.count;
            game.native_with_mod_block_entity(p, move |e| {
                let have = pair_list(&e.nbt, "mi").first().cloned();
                let room = match &have {
                    Some((it, c)) if *it == name => 64u32.saturating_sub(*c),
                    Some(_) => 0,
                    None => 64,
                };
                room.min(count)
            })
            .unwrap_or(0)
        }
    }
}

// Puts a stack into a point; what did not go in is returned.
fn point_put(game: &mut Game<'_>, kind: PointKind, p: [i32; 3], st: ItemStack) -> Option<ItemStack> {
    let mut left = st;
    match kind {
        PointKind::Inv => {
            let rest = inv_slots(game, p, |v| {
                let mut rest = left.clone();
                for slot in v.iter_mut() {
                    if rest.count == 0 {
                        break;
                    }
                    if let Some(have) = slot {
                        if same_stack(have, &rest) && have.count < 64 {
                            let put = (64 - have.count).min(rest.count);
                            have.count += put;
                            rest.count -= put;
                        }
                    }
                }
                for slot in v.iter_mut() {
                    if rest.count == 0 {
                        break;
                    }
                    if slot.is_none() {
                        let mut one = rest.clone();
                        one.count = rest.count.min(64);
                        rest.count -= one.count;
                        *slot = Some(one);
                    }
                }
                rest
            });
            left = rest.unwrap_or(left);
        }
        PointKind::Depot => {
            let name = left.item.to_string();
            let count = left.count;
            let put = game
                .native_with_mod_block_entity(p, move |e| {
                    let mut list = depot_list(&e.nbt);
                    let put = stacks_add(&mut list, &name, count, DEPOT_SLOTS);
                    depot_store(&mut e.nbt, &list);
                    put
                })
                .unwrap_or(0);
            if put > 0 {
                game.native_block_entity_sync(p);
            }
            left.count -= put.min(left.count);
        }
        PointKind::Belt => {
            let name = left.item.to_string();
            let put = game
                .native_with_mod_block_entity(p, move |e| {
                    let mut v = belt_items(&e.nbt);
                    if !v.iter().all(|b| (b.p - 0.5).abs() > 0.3) {
                        return 0;
                    }
                    v.push(BeltItem { item: name, count: 1, p: 0.5, moving: true, pt: 0, pm: 0 });
                    belt_store(&mut e.nbt, &v);
                    1
                })
                .unwrap_or(0);
            if put > 0 {
                game.native_block_entity_sync(p);
            }
            left.count -= put.min(left.count);
        }
        PointKind::Funnel => {
            let Some((behind, facing)) = funnel_behind(game, p) else { return Some(left) };
            match arm_point_kind(game, behind) {
                Some(PointKind::Funnel) | None => {
                    let name = left.item.to_string();
                    let put = funnel_deliver(game, behind, &name, left.count, direction_of(facing), false, None);
                    left.count -= put.min(left.count);
                }
                Some(k) => return point_put(game, k, behind, left),
            }
        }
        PointKind::Saw => {
            let item = BeltItem { item: left.item.to_string(), count: left.count, p: 0.5, moving: false, pt: 0, pm: 0 };
            if saw_accept(game, p, &item) {
                left.count = 0;
            }
        }
        PointKind::CrushWheel => {
            if let Some((gap, _)) = crush_gap(game, p) {
                let item = BeltItem { item: left.item.to_string(), count: left.count, p: 0.5, moving: false, pt: 0, pm: 0 };
                if crusher_accept(game, gap, &item) {
                    left.count = 0;
                }
            }
        }
        PointKind::Millstone => {
            let name = left.item.to_string();
            let ok = recipe_for(game, "create:milling", &name).is_some();
            let count = left.count;
            let put = if ok {
                game.native_with_mod_block_entity(p, move |e| {
                    let have = pair_list(&e.nbt, "mi").first().cloned();
                    let room = match &have {
                        Some((it, c)) if *it == name => 64u32.saturating_sub(*c),
                        Some(_) => 0,
                        None => 64,
                    };
                    let take = room.min(count);
                    if take > 0 {
                        let total = have.map(|v| v.1).unwrap_or(0) + take;
                        pair_store(&mut e.nbt, "mi", &[(name, total)]);
                    }
                    take
                })
                .unwrap_or(0)
            } else {
                0
            };
            if put > 0 {
                game.native_block_entity_sync(p);
            }
            left.count -= put.min(left.count);
        }
        PointKind::Basin => {
            let name = left.item.to_string();
            let count = left.count;
            let put = game
                .native_with_mod_block_entity(p, move |e| {
                    let mut bag = bag_read(&e.nbt, "in");
                    let n = bag_add(&mut bag, &name, count);
                    if n > 0 {
                        bag_write(&mut e.nbt, "in", &bag);
                    }
                    n
                })
                .unwrap_or(0);
            if put > 0 {
                game.native_block_entity_sync(p);
            }
            left.count -= put.min(left.count);
        }
    }
    if left.count == 0 {
        None
    } else {
        Some(left)
    }
}

// What the arm item does on a block: input, then output, then nothing.
fn arm_select(game: &mut Game<'_>, pos: [i32; 3]) {
    let dim = game.dim.id().to_string();
    let what = match ARM_SEL.lock() {
        Ok(mut g) => {
            let list = g.get_or_insert_with(Vec::new);
            let at = list.iter().position(|(d, p, _)| *d == dim && *p == pos);
            match at {
                Some(i) if !list[i].2 => {
                    list[i].2 = true;
                    "output"
                }
                Some(i) => {
                    list.remove(i);
                    "removed"
                }
                None => {
                    if list.len() >= ARM_MAX_POINTS {
                        "too many"
                    } else {
                        list.push((dim.clone(), pos, false));
                        "input"
                    }
                }
            }
        }
        Err(_) => return,
    };
    let at = pos[0].to_string() + " " + &pos[1].to_string() + " " + &pos[2].to_string();
    say(game, &("Mechanical Arm: ".to_string() + what + " at " + &at));
}

// The selection, within the range of an arm at `pos` and of its dimension, taken from the item.
fn arm_take_selection(game: &Game<'_>, pos: [i32; 3]) -> Vec<([i32; 3], bool)> {
    let dim = game.dim.id().to_string();
    let mut out = Vec::new();
    if let Ok(mut g) = ARM_SEL.lock() {
        if let Some(list) = g.as_mut() {
            for (d, p, o) in list.iter() {
                let dx = f64::from(p[0] - pos[0]);
                let dy = f64::from(p[1] - pos[1]);
                let dz = f64::from(p[2] - pos[2]);
                if *d == dim && (dx * dx + dy * dy + dz * dz).sqrt() <= ARM_RANGE + 0.5 {
                    out.push((*p, *o));
                }
            }
            list.clear();
        }
    }
    out
}

// A right-click on an arm: with the arm item, the selection goes to it; with an empty hand, the mode changes.
fn arm_click(game: &mut Game<'_>, pos: [i32; 3], holding_item: bool) {
    if holding_item {
        let pts = arm_take_selection(game, pos);
        if pts.is_empty() {
            say(game, "Mechanical Arm: select blocks with the arm item first");
            return;
        }
        let n = pts.len();
        let text = arm_points_encode(&pts);
        let _ = game.native_with_mod_block_entity(pos, |e| {
            put_text(&mut e.nbt, "pts", &text);
            put_int(&mut e.nbt, "cpi", -1);
            put_int(&mut e.nbt, "ppi", -1);
            put_int(&mut e.nbt, "ph", ARM_SEARCH_IN);
            put_f32(&mut e.nbt, "cpp", -1.0);
            put_int(&mut e.nbt, "ainit", 1);
        });
        game.native_block_entity_sync(pos);
        say(game, &("Mechanical Arm: ".to_string() + &n.to_string() + " points"));
        return;
    }
    let mode = game
        .native_with_mod_block_entity(pos, |e| {
            let m = (get_int(&e.nbt, "sel", 0) + 1) % 3;
            put_int(&mut e.nbt, "sel", m);
            m
        })
        .unwrap_or(0);
    let name = match mode {
        0 => "round robin",
        1 => "forced round robin",
        _ => "prefer first target",
    };
    say(game, &("Mechanical Arm: ".to_string() + name));
}

// The list of inputs (or outputs) as places in the list of all points.
fn arm_list(pts: &[([i32; 3], bool)], outputs: bool) -> Vec<usize> {
    (0..pts.len()).filter(|i| pts[*i].1 == outputs).collect()
}

// What is left of a stack after the outputs have taken what they can (simulateInsertion).
fn arm_simulate(game: &mut Game<'_>, pts: &[([i32; 3], bool)], st: &ItemStack) -> ItemStack {
    let mut rest = st.clone();
    for i in arm_list(pts, true) {
        let (p, _) = pts[i];
        let Some(kind) = arm_point_kind(game, p) else { continue };
        let room = point_room(game, kind, p, &rest);
        rest.count -= room.min(rest.count);
        if rest.count == 0 {
            break;
        }
    }
    rest
}

// How much of a slot of an input the outputs can take (getDistributableAmount).
fn arm_distributable(game: &mut Game<'_>, pts: &[([i32; 3], bool)], kind: PointKind, p: [i32; 3], slot: usize) -> u32 {
    let slots = point_slots(game, kind, p);
    let Some(Some(st)) = slots.get(slot) else { return 0 };
    let mut st = st.clone();
    st.count = st.count.min(64);
    let rest = arm_simulate(game, pts, &st);
    if rest.count == 0 {
        st.count
    } else {
        st.count - rest.count
    }
}

// Where the search for a point starts and stops (round robin goes on from the last one, prefer first from the first, forced
// round robin looks at the next one only).
fn arm_range(len: usize, last: i32, mode: i32) -> (i32, i32) {
    let start = if mode == 2 { 0 } else { last + 1 };
    let end = if mode == 1 { last + 2 } else { len as i32 };
    (start, end.min(len as i32))
}

// Chooses a point to go to (selectIndex): the phase, the point, the start of the move, and the last point of its list.
fn arm_select_point(nbt: &mut Compound, to_input: bool, global: usize, list_index: usize, len: usize) {
    put_int(nbt, "ppi", get_int(nbt, "apt", -1));
    put_int(nbt, "ph", if to_input { ARM_TO_IN } else { ARM_TO_OUT });
    put_int(nbt, "cpi", global as i32);
    put_f32(nbt, "cpp", 0.0);
    let last = if list_index + 1 == len { -1 } else { list_index as i32 };
    put_int(nbt, if to_input { "li" } else { "lo" }, last);
}

// What the claw holds, written into the tag so that the client can draw it.
fn arm_hold_write(nbt: &mut Compound, held: &Option<ItemStack>) {
    match held {
        Some(st) => {
            put_text(nbt, "hi", &st.item.to_string());
            put_int(nbt, "hc", st.count as i32);
        }
        None => {
            put_text(nbt, "hi", "");
            put_int(nbt, "hc", 0);
        }
    }
}

// Each tick of an arm (on the server), as ArmBlockEntity.tick.
fn arm_tick(game: &mut Game<'_>, pos: [i32; 3], entity: &mut ModBlockEntity, speed: f32) {
    if game.serving.is_none() && game.options.dedicated.is_none() {
        return;
    }
    if get_int(&entity.nbt, "ainit", -1) < 0 {
        // a new arm takes what was selected with the item
        let pts = arm_take_selection(game, pos);
        put_text(&mut entity.nbt, "pts", &arm_points_encode(&pts));
        put_int(&mut entity.nbt, "cpi", -1);
        put_int(&mut entity.nbt, "ppi", -1);
        put_int(&mut entity.nbt, "apt", -1);
        put_int(&mut entity.nbt, "li", -1);
        put_int(&mut entity.nbt, "lo", -1);
        put_int(&mut entity.nbt, "ph", ARM_SEARCH_IN);
        put_f32(&mut entity.nbt, "cpp", -1.0);
        put_int(&mut entity.nbt, "ainit", 1);
        arm_hold_write(&mut entity.nbt, &None);
        game.native_block_entity_sync(pos);
        return;
    }
    if entity.items.is_empty() {
        entity.items.push(None);
    }
    let pts = arm_points(&entity.nbt);
    if pts.is_empty() || speed == 0.0 {
        return;
    }
    let dim = game.dim.id().to_string();
    let locked = game.native_neighbor_signal(&dim, pos) > 0;
    let mode = get_int(&entity.nbt, "sel", 0);
    let ph = get_int(&entity.nbt, "ph", ARM_SEARCH_IN);
    let mut cpp = get_f32(&entity.nbt, "cpp");
    if cpp >= 0.0 {
        // on its way: min(256, rpm) / 1024 of the way a tick; at the point it takes or puts
        cpp = (cpp + speed.abs().min(256.0) / 1024.0).min(1.0);
        put_f32(&mut entity.nbt, "cpp", cpp);
        game.native_block_entity_sync(pos);
        if cpp < 1.0 {
            return;
        }
        let at = get_int(&entity.nbt, "cpi", -1);
        let target = pts.get(at.max(0) as usize).copied();
        if ph == ARM_TO_IN {
            // collectItem: the first slot with something that the outputs can take, as much as they can take
            let mut taken: Option<ItemStack> = None;
            if let Some((p, _)) = target {
                if let Some(kind) = arm_point_kind(game, p) {
                    let n = point_slots(game, kind, p).len();
                    for slot in 0..n {
                        let amount = arm_distributable(game, &pts, kind, p, slot);
                        if amount == 0 {
                            continue;
                        }
                        taken = point_extract_slot(game, kind, p, slot, amount);
                        break;
                    }
                }
            }
            let got = taken.is_some();
            if got {
                arm_hold_write(&mut entity.nbt, &taken);
                entity.items[0] = taken;
                put_int(&mut entity.nbt, "ph", ARM_SEARCH_OUT);
                if let Some((p, _)) = target {
                    let at = [f64::from(p[0]) + 0.5, f64::from(p[1]) + 0.5, f64::from(p[2]) + 0.5];
                    // (the pickup sound is left out: `native_play_sound` is on GameLevel, not Game)
                    let _ = at;
                }
            } else {
                put_int(&mut entity.nbt, "ph", ARM_SEARCH_IN);
            }
        } else if ph == ARM_TO_OUT {
            // depositItem: what does not go in stays in the claw
            let held = entity.items[0].take();
            let mut rest = held;
            if let (Some(st), Some((p, _))) = (rest.clone(), target) {
                if let Some(kind) = arm_point_kind(game, p) {
                    rest = point_put(game, kind, p, st);
                }
            }
            let empty = rest.is_none();
            arm_hold_write(&mut entity.nbt, &rest);
            entity.items[0] = rest;
            put_int(&mut entity.nbt, "ph", if empty { ARM_SEARCH_IN } else { ARM_SEARCH_OUT });
        }
        put_int(&mut entity.nbt, "apt", at);
        put_int(&mut entity.nbt, "cpi", -1);
        put_f32(&mut entity.nbt, "cpp", -1.0);
        game.native_block_entity_sync(pos);
        return;
    }
    if ph == ARM_SEARCH_IN {
        // searchForItem
        if locked {
            return;
        }
        let inputs = arm_list(&pts, false);
        let n = inputs.len();
        let last = get_int(&entity.nbt, "li", -1);
        let (start, end) = arm_range(n, last, mode);
        let mut found = false;
        let mut i = start;
        while i < end {
            let gi = inputs[i as usize];
            let (p, _) = pts[gi];
            if let Some(kind) = arm_point_kind(game, p) {
                let slots = point_slots(game, kind, p).len();
                for slot in 0..slots {
                    if arm_distributable(game, &pts, kind, p, slot) != 0 {
                        arm_select_point(&mut entity.nbt, true, gi, i as usize, n);
                        found = true;
                        break;
                    }
                }
            }
            if found {
                break;
            }
            i += 1;
        }
        if found {
            game.native_block_entity_sync(pos);
        } else {
            let mut l = last;
            if mode == 0 {
                l = -1;
            }
            if l == n as i32 - 1 {
                l = -1;
            }
            put_int(&mut entity.nbt, "li", l);
        }
    } else if ph == ARM_SEARCH_OUT {
        // searchForDestination
        let Some(st) = entity.items[0].clone() else {
            put_int(&mut entity.nbt, "ph", ARM_SEARCH_IN);
            return;
        };
        let outputs = arm_list(&pts, true);
        let m = outputs.len();
        let last = get_int(&entity.nbt, "lo", -1);
        let (start, end) = arm_range(m, last, mode);
        let mut found = false;
        let mut i = start;
        while i < end {
            let gi = outputs[i as usize];
            let (p, _) = pts[gi];
            if let Some(kind) = arm_point_kind(game, p) {
                if point_room(game, kind, p, &st) > 0 {
                    arm_select_point(&mut entity.nbt, false, gi, i as usize, m);
                    found = true;
                    break;
                }
            }
            i += 1;
        }
        if found {
            game.native_block_entity_sync(pos);
        } else {
            let mut l = last;
            if mode == 0 {
                l = -1;
            }
            if l == m as i32 - 1 {
                l = -1;
            }
            put_int(&mut entity.nbt, "lo", l);
        }
    }
}

// The angles (degrees) of the base, the lower arm, the upper arm and the head for the claw to reach a point: ArmAngleTarget
// of the jar. The claw faces down for the points of this port, so the wrist goes half a block over the point.
const ARM_L1: f64 = 0.875;
const ARM_L2: f64 = 0.9375;
const ARM_NO_TARGET: [f64; 3] = [135.0, 45.0, 0.0];

fn rot_x(v: [f64; 3], deg: f64) -> [f64; 3] {
    let a = deg.to_radians();
    let (s, c) = (a.sin(), a.cos());
    [v[0], v[1] * c - v[2] * s, v[2] * c + v[1] * s]
}

fn rot_y(v: [f64; 3], deg: f64) -> [f64; 3] {
    let a = deg.to_radians();
    let (s, c) = (a.sin(), a.cos());
    [v[0] * c + v[2] * s, v[1], v[2] * c - v[0] * s]
}

fn arm_angles(pos: [i32; 3], ceiling: bool, target: [f64; 3], claw_offset: [f64; 3]) -> [f64; 4] {
    let origin = [
        f64::from(pos[0]) + 0.5,
        f64::from(pos[1]) + 0.5 + if ceiling { -0.375 } else { 0.375 },
        f64::from(pos[2]) + 0.5,
    ];
    // the wrist is half a block from the target on the side the claw comes from (over it, for the claw faces down)
    let claw = [target[0] + claw_offset[0], target[1] + claw_offset[1], target[2] + claw_offset[2]];
    let mut diff = [claw[0] - origin[0], claw[1] - origin[1], claw[2] - origin[2]];
    let h = (diff[0] * diff[0] + diff[2] * diff[2]).sqrt();
    let mut base = diff[0].atan2(diff[2]).to_degrees() + 180.0;
    if ceiling {
        diff[1] = -diff[1];
        base = 180.0 - base;
    }
    let elev = diff[1].atan2(h).to_degrees();
    let d = (diff[1] * diff[1] + h * h).sqrt().clamp(0.125, ARM_L1 + ARM_L2);
    let mut lower = ((-ARM_L2 * ARM_L2 + ARM_L1 * ARM_L1 + d * d) / (2.0 * ARM_L1 * d)).acos().to_degrees() + elev;
    let mut upper = ((-d * d + ARM_L1 * ARM_L1 + ARM_L2 * ARM_L2) / (2.0 * ARM_L2 * ARM_L1)).acos().to_degrees();
    if lower.is_nan() {
        lower = 0.0;
    }
    if upper.is_nan() {
        upper = 0.0;
    }
    // where the head ends up with these angles, to aim the claw at the target itself
    let mut p = rot_x([0.0, ARM_L2, 0.0], upper + 180.0);
    p = [p[0], p[1] + ARM_L1, p[2]];
    p = rot_x(p, lower - 90.0);
    p = rot_y(p, base);
    p = rot_x(p, if ceiling { 180.0 } else { 0.0 });
    p = [p[0] + origin[0], p[1] + origin[1], p[2] + origin[2]];
    let mut v = [target[0] - p[0], target[1] - p[1], target[2] - p[2]];
    if ceiling {
        v[1] = -v[1];
    }
    let hv = (v[0] * v[0] + v[2] * v[2]).sqrt();
    let head = lower + upper + 135.0 - v[1].atan2(hv).to_degrees();
    [base, lower, upper, -head]
}

// The centre of a point, where the claw aims (a depot is a little lower).
// The point the claw aims at and the side it comes from (half a block towards it), for a block, as the types of the jar have it:
// a depot or a saw 0.875 up, a funnel 0.15 behind its centre and from its mouth, a crushing wheel over the gap, the rest at
// their centre from above.
fn arm_target(game: &Game<'_>, p: [i32; 3]) -> ([f64; 3], [f64; 3]) {
    let name = game.native_block(p);
    let c = [f64::from(p[0]) + 0.5, f64::from(p[1]) + 0.5, f64::from(p[2]) + 0.5];
    if name == DEPOT_BLOCK || name == "create:mechanical_saw" {
        return ([c[0], f64::from(p[1]) + 0.875, c[2]], [0.0, 0.5, 0.0]);
    }
    if funnel_brass(&name).is_some() {
        if let Some(f) = game.native_block_property(p, "facing").and_then(|v| parse_dir(&v)) {
            let f = [f64::from(f[0]), f64::from(f[1]), f64::from(f[2])];
            return ([c[0] - f[0] * 0.15, c[1] - f[1] * 0.15, c[2] - f[2] * 0.15], [f[0] * 0.5, f[1] * 0.5, f[2] * 0.5]);
        }
    }
    if name == "create:crushing_wheel" {
        if let Some((gap, _)) = crush_gap(game, p) {
            return ([f64::from(gap[0]) + 0.5, f64::from(gap[1]) + 1.0, f64::from(gap[2]) + 0.5], [0.0, 0.5, 0.0]);
        }
    }
    (c, [0.0, 0.5, 0.0])
}

fn lerp(a: f64, b: f64, t: f64) -> f64 {
    a + (b - a) * t
}

// AngleHelper.angleLerp: the short way round.
fn angle_lerp(pct: f64, current: f64, target: f64) -> f64 {
    current + shortest(current, target) * pct
}

fn shortest(a: f64, b: f64) -> f64 {
    let d = (b - a).rem_euclid(360.0);
    if d > 180.0 {
        d - 360.0
    } else {
        d
    }
}

// The four angles of the arm at a moment of its move (tickMovementProgress): the base turns to the point all the way, the arms
// go to the pose of no target in the first half and from it to the point in the second.
fn arm_pose(prev: Option<[f64; 4]>, target: Option<[f64; 4]>, progress: f64) -> [f64; 4] {
    let prev_pose = prev.unwrap_or([0.0, ARM_NO_TARGET[0], ARM_NO_TARGET[1], ARM_NO_TARGET[2]]);
    let t = target;
    let base = angle_lerp(progress, prev_pose[0], t.map(|a| a[0]).unwrap_or(prev_pose[0]));
    let none = [0.0, ARM_NO_TARGET[0], ARM_NO_TARGET[1], ARM_NO_TARGET[2]];
    let (from, to) = if progress < 0.5 { (prev_pose, none) } else { (none, t.unwrap_or(none)) };
    let k = if progress >= 1.0 { 1.0 } else { (progress % 0.5) * 2.0 };
    [
        base,
        lerp(from[1], to[1], k),
        lerp(from[2], to[2], k),
        angle_lerp(k, from[3] % 360.0, to[3] % 360.0),
    ]
}

// The arm as the game draws it: ArmRenderer chain, from the centre of the block. The arm is drawn
// at the pose of its move; when it is not moving it stays over the point it came to.
fn arm_submit(game: &Game<'_>, pos: [i32; 3], state: BlockStateId, entity: &ModBlockEntity, draw: &mut BlockEntityDraw) {
    let ceiling = game.native_block_state_property(state, "ceiling").map(|v| v.to_string()) == Some("true".to_string());
    let speed = f64::from(get_f32(&entity.nbt, "speed"));
    let pts = arm_points(&entity.nbt);
    let cpi = get_int(&entity.nbt, "cpi", -1);
    let ppi = get_int(&entity.nbt, "ppi", -1);
    let apt = get_int(&entity.nbt, "apt", -1);
    let cpp = f64::from(get_f32(&entity.nbt, "cpp"));
    let pose_of = |i: i32| -> Option<[f64; 4]> {
        if i < 0 {
            return None;
        }
        let (p, _) = pts.get(i as usize)?;
        let (target, offset) = arm_target(game, *p);
        Some(arm_angles(pos, ceiling, target, offset))
    };
    let pose: [f64; 4] = if cpi >= 0 && cpp >= 0.0 {
        let step = if speed != 0.0 { speed.abs().min(256.0) / 1024.0 } else { 0.0 };
        let q = (cpp + step * f64::from(draw.partial)).clamp(0.0, 1.0);
        arm_pose(pose_of(ppi), pose_of(cpi), q)
    } else {
        // at rest: over the point it came to (progress 1), or in the pose of no target
        arm_pose(None, pose_of(apt), 1.0)
    };
    // what the claw holds comes in the tag: the client copy has no item slots
    let hold_name = get_text(&entity.nbt, "hi");
    let held: Option<ItemStack> = if hold_name.is_empty() {
        None
    } else {
        Some(ItemStack { item: Arc::from(hold_name.as_str()), count: get_int(&entity.nbt, "hc", 1).max(1) as u32, damage: 0, extra: None })
    };
    // the claw opens by 3/16 for a block, 5/64 for another item, 1/16 for nothing
    let block_item = held
        .as_ref()
        .map(|st| game.pack.assets.registry.default_state(&st.item).is_some())
        .unwrap_or(false);
    let gap = if held.is_some() {
        if block_item {
            0.1875
        } else {
            0.078125
        }
    } else {
        0.0625
    };
    draw.push();
    // everything is drawn from the centre of the block, turned over for an arm on a ceiling
    draw.translate([0.5, 0.5, 0.5]);
    if ceiling {
        draw.rotate_about([1.0, 0.0, 0.0], 180.0, [0.0, 0.0, 0.0]);
    }
    // the cog turns with the kinetics, about the axis through the block
    draw.push();
    draw.translate([-0.5, -0.5, -0.5]);
    draw.rotate_about([0.0, 1.0, 0.0], spin_degrees(pos, 1, speed, draw), [0.5, 0.5, 0.5]);
    game.native_draw_block(draw, "create:mechanical_arm_cog_part", &[]);
    draw.pop();
    // transformBase, transformLowerArm, transformUpperArm, transformHead as the jar has them
    draw.translate([0.0, 0.25, 0.0]);
    draw.rotate_about([0.0, 1.0, 0.0], pose[0] as f32, [0.0, 0.0, 0.0]);
    game.native_draw_block(draw, "create:mechanical_arm_base_part", &[]);
    draw.translate([0.0, 0.125, 0.0]);
    draw.rotate_about([1.0, 0.0, 0.0], pose[1] as f32, [0.0, 0.0, 0.0]);
    game.native_draw_block(draw, "create:mechanical_arm_lower_body_part", &[]);
    draw.translate([0.0, 0.0, -0.875]);
    draw.rotate_about([1.0, 0.0, 0.0], (pose[2] - 180.0) as f32, [0.0, 0.0, 0.0]);
    game.native_draw_block(draw, "create:mechanical_arm_upper_body_part", &[]);
    draw.translate([0.0, 0.0, -0.9375]);
    draw.rotate_about([1.0, 0.0, 0.0], (pose[3] - 45.0) as f32, [0.0, 0.0, 0.0]);
    game.native_draw_block(draw, "create:mechanical_arm_claw_base_part", &[]);
    draw.push();
    draw.translate([0.0, gap as f32, -0.375]);
    game.native_draw_block(draw, "create:mechanical_arm_upper_claw_grip_part", &[]);
    draw.pop();
    draw.push();
    draw.translate([0.0, -(gap as f32), -0.375]);
    game.native_draw_block(draw, "create:mechanical_arm_lower_claw_grip_part", &[]);
    draw.pop();
    if let Some(st) = held {
        // as ArmRenderer: turned down 90 degrees about x, moved 0.625 (0.5625 for a block) along the claw, scaled 0.625 (0.5 for a
        // block) and drawn as an item in a frame is
        draw.push();
        draw.rotate_about([1.0, 0.0, 0.0], 90.0, [0.0, 0.0, 0.0]);
        draw.translate([0.0, if block_item { -0.5625 } else { -0.625 }, 0.0]);
        let k = if block_item { 0.5 } else { 0.625 };
        draw.scale([k, k, k]);
        game.native_draw_item(draw, &st, DisplayContext::Fixed, None, pos[0] ^ pos[2]);
        draw.pop();
    }
    draw.pop();
}

// ---- the sequenced gearshift ----
// Create's SequencedGearshiftBlockEntity: up to five instructions run one after the other from a rising redstone
// signal. Turn by angle and turn to move a piston/pulley/gantry run for the time the turn takes at the input speed
// (angle: ceil(angle / (0.3 * rpm * |speed modifier|)) + 2 ticks; distance: the same with rpm / 512 blocks a tick),
// delay runs for its value in ticks, await waits for the next rising signal, end (or the end of the list) stops.
// Idle, it hands nothing on; while it turns it hands on the input times the modifier of the instruction (x2, x1,
// -x1, -x2) on the side that is not its input. Its state property is the running instruction plus one (0 idle).
// The block entity keeps: sqi (the instructions as text), sqc (running instruction, -1 idle), sqd (its duration
// in ticks, -1 while it awaits), sqt (ticks run), sqs (the input speed the duration was made for), sqw (the
// signal of the last tick), sqm (the speed modifier it hands on now).
const SEQ_BLOCK: &str = "create:sequenced_gearshift";
const SEQ_MENU: &str = "create:sequenced_gearshift";
const SEQ_ROWS: usize = 5;
const SQ_ANGLE: i32 = 0;
const SQ_DISTANCE: i32 = 1;
const SQ_DELAY: i32 = 2;
const SQ_AWAIT: i32 = 3;
const SQ_END: i32 = 4;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct SeqStep {
    kind: i32,
    modi: i32,
    value: i32,
}

// (has a value, has a speed, largest value, shift step, default value), as SequencerInstructions.
fn seq_limits(kind: i32) -> (bool, bool, i32, i32, i32) {
    match kind {
        SQ_ANGLE => (true, true, 360, 45, 90),
        SQ_DISTANCE => (true, true, 128, 5, 5),
        SQ_DELAY => (true, false, 600, 20, 10),
        _ => (false, false, 0, 0, 0),
    }
}

fn seq_new(kind: i32) -> SeqStep {
    let (_, _, _, _, default) = seq_limits(kind);
    SeqStep { kind, modi: 1, value: default }
}

// Instruction.createDefault: one turn of 90 degrees, then the end.
fn seq_default() -> Vec<SeqStep> {
    let mut list = vec![SeqStep { kind: SQ_ANGLE, modi: 1, value: 90 }];
    while list.len() < SEQ_ROWS {
        list.push(seq_new(SQ_END));
    }
    list
}

fn seq_encode(list: &[SeqStep]) -> String {
    let parts: Vec<String> = list
        .iter()
        .map(|s| s.kind.to_string() + "," + &s.modi.to_string() + "," + &s.value.to_string())
        .collect();
    parts.join(";")
}

fn seq_decode(text: &str) -> Vec<SeqStep> {
    let mut out: Vec<SeqStep> = Vec::new();
    for part in text.split(';') {
        let n: Vec<i32> = part.split(',').filter_map(|v| v.parse::<i32>().ok()).collect();
        if n.len() == 3 && (0..=4).contains(&n[0]) && matches!(n[1], -2 | -1 | 1 | 2) {
            out.push(SeqStep { kind: n[0], modi: n[1], value: n[2] });
        }
    }
    if out.is_empty() {
        return seq_default();
    }
    while out.len() < SEQ_ROWS {
        out.push(seq_new(SQ_END));
    }
    out.truncate(SEQ_ROWS);
    out
}

fn seq_list(nbt: &Compound) -> Vec<SeqStep> {
    seq_decode(&get_text(nbt, "sqi"))
}

// Instruction.getDuration, in ticks (-1 awaits a pulse); a turn at no speed never ends.
fn seq_duration(step: &SeqStep, speed: f32) -> i32 {
    let s = speed.abs() * (step.modi.abs() as f32);
    match step.kind {
        SQ_ANGLE | SQ_DISTANCE => {
            if s <= 0.0 {
                return i32::MAX / 2;
            }
            let rate = if step.kind == SQ_ANGLE { s * 0.3 } else { s / 512.0 };
            ((step.value as f32 / rate).ceil() as i32).saturating_add(2)
        }
        SQ_DELAY => step.value,
        SQ_AWAIT => -1,
        _ => 0,
    }
}

// Instruction.getSpeedModifier: only the turning instructions hand rotation on.
fn seq_modifier(step: &SeqStep) -> f32 {
    let (_, has_speed, _, _, _) = seq_limits(step.kind);
    if has_speed {
        step.modi as f32
    } else {
        0.0
    }
}

fn seq_show(game: &mut Game<'_>, pos: [i32; 3], state: i32) {
    // the states of the block are named (idle, then one for each of the first five instructions)
    let names = ["idle", "one", "two", "three", "four", "five"];
    let w: &str = names[state.clamp(0, 5) as usize];
    let same = game.native_block_property(pos, "state").map(|v| v == w).unwrap_or(true);
    if !same {
        game.native_set_block_property(pos, "state", w);
    }
}

// SequencedGearshiftBlockEntity.run: starts instruction `i`, or goes idle at an end or past the list.
fn seq_run(game: &mut Game<'_>, pos: [i32; 3], nbt: &mut Compound, list: &[SeqStep], i: i32, speed: f32) -> i32 {
    if i < 0 || i as usize >= list.len() || list[i as usize].kind == SQ_END {
        put_int(nbt, "sqc", -1);
        put_int(nbt, "sqd", -1);
        put_int(nbt, "sqt", 0);
        put_f32(nbt, "sqm", 0.0);
        seq_show(game, pos, 0);
        return -1;
    }
    let step = list[i as usize];
    put_int(nbt, "sqc", i);
    put_int(nbt, "sqd", seq_duration(&step, speed));
    put_int(nbt, "sqt", 0);
    put_f32(nbt, "sqs", speed);
    put_f32(nbt, "sqm", seq_modifier(&step));
    seq_show(game, pos, i + 1);
    i
}

// One tick; `speed` is the input speed. Returns whether something the clients draw changed.
fn seq_tick(game: &mut Game<'_>, pos: [i32; 3], nbt: &mut Compound, speed: f32) -> bool {
    if game.serving.is_none() && game.options.dedicated.is_none() {
        return false;
    }
    let dim = game.dim.id().to_string();
    let power = game.native_neighbor_signal(&dim, pos) > 0;
    let was = get_int(nbt, "sqw", 0) == 1;
    put_int(nbt, "sqw", i32::from(power));
    let list = seq_list(nbt);
    let mut cur = get_int(nbt, "sqc", -1);
    let before = get_f32(nbt, "sqm");
    let mut changed = false;
    if cur >= 0 && cur as usize >= list.len() {
        cur = seq_run(game, pos, nbt, &list, -1, speed);
        changed = true;
    }
    if cur < 0 {
        seq_show(game, pos, 0);
    }
    // a rising signal starts the sequence, or ends an await
    if power && !was {
        if cur < 0 {
            cur = seq_run(game, pos, nbt, &list, 0, speed);
            changed = true;
        } else if list[cur as usize].kind == SQ_AWAIT {
            cur = seq_run(game, pos, nbt, &list, cur + 1, speed);
            changed = true;
        }
    }
    // the input speed changed under a running turn
    if cur >= 0 {
        let last = get_f32(nbt, "sqs");
        if last.to_bits() != speed.to_bits() {
            let step = list[cur as usize];
            if last == 0.0 && speed != 0.0 {
                cur = seq_run(game, pos, nbt, &list, cur, speed);
            } else {
                let dur = get_int(nbt, "sqd", -1);
                let t = get_int(nbt, "sqt", 0);
                if dur > 0 && matches!(step.kind, SQ_ANGLE | SQ_DISTANCE) {
                    let done = (t as f32 / dur as f32).clamp(0.0, 1.0);
                    let fresh = seq_duration(&step, speed);
                    put_int(nbt, "sqd", fresh);
                    put_int(nbt, "sqt", (fresh as f32 * done) as i32);
                }
                put_f32(nbt, "sqs", speed);
            }
            changed = true;
        }
    }
    if cur >= 0 {
        let dur = get_int(nbt, "sqd", -1);
        let t = get_int(nbt, "sqt", 0);
        if dur >= 0 {
            if t < dur {
                put_int(nbt, "sqt", t + 1);
            } else {
                cur = seq_run(game, pos, nbt, &list, cur + 1, speed);
                changed = true;
            }
        }
    }
    let _ = cur;
    if get_f32(nbt, "sqm").to_bits() != before.to_bits() {
        changed = true;
    }
    changed
}

// What the screen shows: the running instruction, then kind, modifier and value of each row.
fn seq_data(nbt: &Compound) -> Vec<i32> {
    let mut out = vec![get_int(nbt, "sqc", -1)];
    for s in seq_list(nbt) {
        out.push(s.kind);
        out.push(s.modi);
        out.push(s.value);
    }
    out
}

// ---- the sequenced gearshift screen: five rows, each with the instruction, its value and its speed ----
const SEQ_W: f32 = 216.0;
const SEQ_H: f32 = 140.0;
const SEQ_ROW_Y: f32 = 24.0;
const SEQ_ROW_H: f32 = 20.0;
const SEQ_TYPE: (f32, f32) = (20.0, 76.0);
const SEQ_BIG_DOWN: (f32, f32) = (98.0, 14.0);
const SEQ_DOWN: (f32, f32) = (112.0, 12.0);
const SEQ_VALUE: (f32, f32) = (124.0, 34.0);
const SEQ_UP: (f32, f32) = (158.0, 12.0);
const SEQ_BIG_UP: (f32, f32) = (170.0, 14.0);
const SEQ_SPEED: (f32, f32) = (188.0, 22.0);

fn seq_short(kind: i32) -> &'static str {
    match kind {
        SQ_ANGLE => "Turn",
        SQ_DISTANCE => "Piston",
        SQ_DELAY => "Delay",
        SQ_AWAIT => "Await",
        _ => "End",
    }
}

fn seq_describe(kind: i32) -> &'static str {
    match kind {
        SQ_ANGLE => "Turn by angle",
        SQ_DISTANCE => "Turn to move Piston/Pulley/Gantry",
        SQ_DELAY => "Timed Delay",
        SQ_AWAIT => "Await new Redstone Pulse",
        _ => "End",
    }
}

// forward turns clockwise, reverse counter-clockwise: tap to go round x2, x1, reverse x1, reverse x2
fn seq_speed_label(modi: i32) -> &'static str {
    match modi {
        2 => "x2 >",
        -1 => "< x1",
        -2 => "< x2",
        _ => "x1 >",
    }
}

fn seq_value_text(s: &SeqStep) -> String {
    match s.kind {
        SQ_ANGLE => s.value.to_string() + "\u{b0}",
        SQ_DISTANCE => s.value.to_string() + "m",
        SQ_DELAY => {
            if s.value >= 20 {
                (s.value / 20).to_string() + "s"
            } else {
                s.value.to_string() + "t"
            }
        }
        _ => String::new(),
    }
}

// The button id under a press at `at` (GUI pixels from the screen top left): 100 + 10 * row + part
// (0 instruction, 1 and 4 value down and up by a step, 2 and 3 by one, 5 speed).
fn seq_hit(at: [f32; 2]) -> Option<i32> {
    for r in 0..SEQ_ROWS {
        let y = SEQ_ROW_Y + r as f32 * SEQ_ROW_H;
        if at[1] < y + 1.0 || at[1] >= y + 17.0 {
            continue;
        }
        let inside = |c: (f32, f32)| at[0] >= c.0 && at[0] < c.0 + c.1;
        let base = 100 + r as i32 * 10;
        if inside(SEQ_TYPE) {
            return Some(base);
        }
        if inside(SEQ_BIG_DOWN) {
            return Some(base + 1);
        }
        if inside(SEQ_DOWN) {
            return Some(base + 2);
        }
        if inside(SEQ_UP) {
            return Some(base + 3);
        }
        if inside(SEQ_BIG_UP) {
            return Some(base + 4);
        }
        if inside(SEQ_SPEED) {
            return Some(base + 5);
        }
    }
    None
}

fn seq_button(game: &Game<'_>, batch: &mut HudBatch, ox: f32, y: f32, col: (f32, f32), label: &str, hot: bool, on: bool) {
    let face = if on {
        0xFFF3E3B8
    } else if hot {
        0xFFD8BC83
    } else {
        BEIGE
    };
    game.native_fill(batch, [ox + col.0, y + 1.0, col.1, 16.0], GOLD_DARK);
    game.native_fill(batch, [ox + col.0 + 1.0, y + 2.0, col.1 - 2.0, 14.0], face);
    let w = game.native_text_width(label);
    game.native_text(batch, label, [ox + col.0 + (col.1 - w) / 2.0, y + 5.0], 0x3A2412, false);
}

fn seq_draw(game: &Game<'_>, data: &[i32], batch: &mut HudBatch, origin: [f32; 2]) {
    let (ox, oy) = (origin[0], origin[1]);
    let running = data.first().copied().unwrap_or(-1);
    let cursor = game.native_cursor();
    let over = seq_hit([cursor[0] - ox, cursor[1] - oy]);
    game.native_fill(batch, [ox + 2.0, oy + 2.0, SEQ_W - 4.0, SEQ_H - 4.0], 0xFF1B100D);
    centred(game, batch, "Sequenced Gearshift", ox + SEQ_W / 2.0, oy + 9.0, 0xE9D3A0);
    let mut hint = "Redstone pulse starts the sequence";
    for r in 0..SEQ_ROWS {
        let y = oy + SEQ_ROW_Y + r as f32 * SEQ_ROW_H;
        let kind = data.get(1 + r * 3).copied().unwrap_or(SQ_END);
        let modi = data.get(2 + r * 3).copied().unwrap_or(1);
        let value = data.get(3 + r * 3).copied().unwrap_or(0);
        let step = SeqStep { kind, modi, value };
        let (has_value, has_speed, _, _, _) = seq_limits(kind);
        let base = 100 + r as i32 * 10;
        let hot = |part: i32| over == Some(base + part);
        if let Some(id) = over {
            if (id - 100) / 10 == r as i32 {
                hint = if (id - 100) % 10 == 5 {
                    "Speed: tap for x2, x1, then < reverse x1, x2"
                } else {
                    seq_describe(kind)
                };
            }
        }
        // the number of the row, lit while its instruction runs
        let lit = running == r as i32;
        game.native_fill(batch, [ox + 6.0, y + 1.0, 12.0, 16.0], if lit { 0xFFF3E3B8 } else { GOLD_DARK });
        let n = (r + 1).to_string();
        game.native_text(batch, &n, [ox + 9.0, y + 5.0], if lit { 0x3A2412 } else { 0xE9D3A0 }, false);
        seq_button(game, batch, ox, y, SEQ_TYPE, seq_short(kind), hot(0), false);
        if has_value {
            seq_button(game, batch, ox, y, SEQ_BIG_DOWN, "--", hot(1), false);
            seq_button(game, batch, ox, y, SEQ_DOWN, "-", hot(2), false);
            let text = seq_value_text(&step);
            let w = game.native_text_width(&text);
            game.native_text(batch, &text, [ox + SEQ_VALUE.0 + (SEQ_VALUE.1 - w) / 2.0, y + 5.0], 0xE9D3A0, false);
            seq_button(game, batch, ox, y, SEQ_UP, "+", hot(3), false);
            seq_button(game, batch, ox, y, SEQ_BIG_UP, "++", hot(4), false);
        }
        if has_speed {
            seq_button(game, batch, ox, y, SEQ_SPEED, seq_speed_label(modi), hot(5), false);
        }
    }
    centred(game, batch, hint, ox + SEQ_W / 2.0, oy + SEQ_ROW_Y + SEQ_ROWS as f32 * SEQ_ROW_H + 6.0, 0xCDBA8C);
}

// A button of the screen, on the server: edits the instructions and stops the sequence, as the configure packet does.
fn seq_press(nbt: &mut Compound, id: i32) {
    if !(100..150).contains(&id) {
        return;
    }
    let row = ((id - 100) / 10) as usize;
    let part = (id - 100) % 10;
    let mut list = seq_list(nbt);
    if row >= list.len() {
        return;
    }
    let mut s = list[row];
    let (has_value, has_speed, max, step, _) = seq_limits(s.kind);
    match part {
        0 => {
            let keep = s.modi;
            s = seq_new((s.kind + 1) % 5);
            s.modi = keep;
        }
        1 | 2 | 3 | 4 if has_value => {
            let delta = match part {
                1 => -step,
                2 => -1,
                3 => 1,
                _ => step,
            };
            s.value = (s.value + delta).clamp(1, max);
        }
        5 if has_speed => {
            s.modi = match s.modi {
                2 => 1,
                1 => -1,
                -1 => -2,
                _ => 2,
            };
        }
        _ => return,
    }
    list[row] = s;
    put_text(nbt, "sqi", &seq_encode(&list));
    put_int(nbt, "sqc", -1);
    put_int(nbt, "sqd", -1);
    put_int(nbt, "sqt", 0);
    put_f32(nbt, "sqm", 0.0);
    // a signal that is already there does not start the new sequence
    put_int(nbt, "sqw", 1);
}

// ---- the mechanical piston, its extension poles and its head ----
// Create's pistons: poles behind the piston give its range (one block each, at most 64); the head moves out
// along the facing pushing the blocks in front of it (the line ahead and what is glued to it) and, sticky,
// pulls what is attached to it back. The rotation moves it rpm / 512 blocks a tick (at most half a block), the
// direction by the sign of the rotation. The blocks of the arm are real and step one block at a time (a pole
// takes the place of the head and the head moves on); between the steps the head glides, drawn by the piston with
// the head block hidden, and an unseen shulker carries whoever stands on an upward head. With a block ahead to
// push, the head steps from block to block. A block
// that cannot be pushed (a wall, a block that cannot be moved) holds the piston until it can. The block
// entity keeps pext (blocks out) and ppg (progress to the next block, -1 to 1).
const PISTON_HEAD: &str = "create:mechanical_piston_head";
const PISTON_POLE: &str = "create:piston_extension_pole";
const PISTON_MAX_POLES: i32 = 64;

fn pcell(pos: [i32; 3], dir: [i32; 3], k: i32) -> [i32; 3] {
    [pos[0] + dir[0] * k, pos[1] + dir[1] * k, pos[2] + dir[2] * k]
}

fn pole_aligned(game: &Game<'_>, p: [i32; 3], axis: usize) -> bool {
    game.native_block(p).to_string() == PISTON_POLE
        && game
            .native_block_property(p, "facing")
            .and_then(|v| parse_dir(&v))
            .map(|d| axis_of(d) == axis)
            .unwrap_or(false)
}

// The blocks that the poles behind the piston allow it to go out.
fn piston_range(game: &Game<'_>, pos: [i32; 3], dir: [i32; 3]) -> i32 {
    let axis = axis_of(dir);
    let mut n = 0;
    while n < PISTON_MAX_POLES && pole_aligned(game, pcell(pos, dir, -(n + 1)), axis) {
        n += 1;
    }
    n
}

fn piston_intact(game: &Game<'_>, pos: [i32; 3], dir: [i32; 3], ext: i32) -> bool {
    if ext <= 0 {
        return true;
    }
    for k in 1..ext {
        if !pole_aligned(game, pcell(pos, dir, k), axis_of(dir)) {
            return false;
        }
    }
    game.native_block(pcell(pos, dir, ext)).to_string() == PISTON_HEAD
}

fn piston_free(game: &Game<'_>, p: [i32; 3]) -> bool {
    let n = game.native_block(p).to_string();
    is_air(&n) || matches!(n.as_str(), "minecraft:water" | "minecraft:lava" | "minecraft:bubble_column")
}

fn piston_put(game: &mut Game<'_>, p: [i32; 3], name: &str, props: &[(&str, &str)]) -> bool {
    let dim = game.dim.id().to_string();
    let Some(base) = game.pack.assets.registry.default_state(name) else { return false };
    game.native_set_block(&dim, p, base, 3);
    for (k, v) in props {
        game.native_set_block_property(p, k, v);
    }
    if name == PISTON_HEAD || name == PISTON_POLE {
        game.native_set_block_property(p, "hidden", "false");
    }
    true
}

// Takes away the head and the poles in front of `pos` (the arm of a piston that is gone or reset).
fn piston_scan_clear(game: &mut Game<'_>, pos: [i32; 3], dir: [i32; 3]) {
    let dim = game.dim.id().to_string();
    for k in 1..=(PISTON_MAX_POLES + 1) {
        let c = pcell(pos, dir, k);
        if pole_aligned(game, c, axis_of(dir)) {
            game.native_set_block(&dim, c, BlockStateId(0), 3);
            continue;
        }
        if game.native_block(c).to_string() == PISTON_HEAD {
            game.native_set_block(&dim, c, BlockStateId(0), 3);
        }
        break;
    }
}

fn piston_show(game: &mut Game<'_>, pos: [i32; 3], ext: i32, moving: bool) {
    let want = if moving {
        "moving"
    } else if ext > 0 {
        "extended"
    } else {
        "retracted"
    };
    let same = game.native_block_property(pos, "state").map(|v| v == want).unwrap_or(true);
    if !same {
        game.native_set_block_property(pos, "state", want);
    }
}

// The blocks that go with the head: from the cell in front of it, what is pushed (the line ahead, when `push`)
// and what is glued to those. Err when something in the way cannot move or there are too many.
fn piston_collect(game: &mut Game<'_>, start: [i32; 3], dir: [i32; 3], push: bool) -> Result<Vec<([i32; 3], String)>, ()> {
    let boxes = glue_boxes_here(game);
    let mut found: Vec<([i32; 3], String)> = Vec::new();
    let mut seen: HashSet<[i32; 3]> = HashSet::new();
    let mut queue: Vec<[i32; 3]> = vec![start];
    seen.insert(start);
    let mut i = 0;
    while i < queue.len() {
        let p = queue[i];
        i += 1;
        let Some(name) = movable_name(game, p) else {
            if p == start && push && !piston_free(game, p) {
                return Err(());
            }
            continue;
        };
        // glue can reach the arm or the piston itself: they stay (the head carries only what lies ahead of it)
        let behind = {
            let a = axis_of(dir);
            let along = (p[a] - start[a]) * dir[a];
            (0..3).all(|k| k == a || p[k] == start[k]) && along < 0
        };
        if name == PISTON_HEAD || name == PISTON_POLE || behind {
            if p == start {
                return Err(());
            }
            continue;
        }
        if found.len() >= BEARING_MAX_BLOCKS {
            return Err(());
        }
        found.push((p, name));
        let mut next: Vec<([i32; 3], bool)> = Vec::new();
        if push {
            next.push((add3(p, dir), true));
        }
        for a in 0..3 {
            for d in [-1, 1] {
                let mut q = p;
                q[a] += d;
                if glued(&boxes, p, q) {
                    next.push((q, false));
                }
            }
        }
        for (q, pushed) in next {
            if seen.contains(&q) {
                continue;
            }
            if movable_name(game, q).is_some() {
                seen.insert(q);
                queue.push(q);
            } else if pushed && !piston_free(game, q) {
                return Err(());
            }
        }
    }
    Ok(found)
}

// Moves the blocks (with the data of their block entities) one step; the foremost first. Nothing moves unless
// every block has room.
fn piston_move(game: &mut Game<'_>, mut list: Vec<([i32; 3], String)>, step: [i32; 3]) -> bool {
    list.sort_by_key(|(p, _)| -(p[0] * step[0] + p[1] * step[1] + p[2] * step[2]));
    let cells: HashSet<[i32; 3]> = list.iter().map(|(p, _)| *p).collect();
    for (p, _) in &list {
        let q = add3(*p, step);
        if !cells.contains(&q) && !piston_free(game, q) {
            return false;
        }
    }
    glue_shift(game, &cells, step);
    let dim = game.dim.id().to_string();
    for (p, name) in &list {
        let q = add3(*p, step);
        let state = game.world.block(p[0], p[1], p[2]);
        let key = (p[0], p[1], p[2]);
        let tag = game.world.block_entities.get(&key).map(|be| horizon_client::save::encode_block_entity(key, be, name));
        game.world.block_entities.remove(&key);
        game.native_set_block(&dim, *p, BlockStateId(0), 3);
        game.native_set_block(&dim, q, state, 3);
        if let Some(Tag::Compound(mut c)) = tag {
            c.insert(JavaString::from("x"), Tag::Int(q[0]));
            c.insert(JavaString::from("y"), Tag::Int(q[1]));
            c.insert(JavaString::from("z"), Tag::Int(q[2]));
            if let Some((_, be)) = horizon_client::save::decode_block_entity(&Tag::Compound(c)) {
                game.world.block_entities.insert((q[0], q[1], q[2]), be);
            }
        }
    }
    true
}

// The head goes one block out: the blocks in front of it are pushed on, a pole takes the place of the old head.
fn piston_extend(game: &mut Game<'_>, pos: [i32; 3], dir: [i32; 3], ext: i32, sticky: bool) -> bool {
    let head = pcell(pos, dir, ext + 1);
    let Ok(list) = piston_collect(game, head, dir, true) else { return false };
    if !piston_move(game, list, dir) {
        return false;
    }
    let face = dir_name(dir);
    if ext >= 1 {
        piston_put(game, pcell(pos, dir, ext), PISTON_POLE, &[("facing", face)]);
    }
    piston_put(game, head, PISTON_HEAD, &[("facing", face), ("type", if sticky { "sticky" } else { "normal" })]);
    // The poles are one chain that slides through the piston: what goes out in front is taken from the back (the
    // farthest pole), so the poles behind get fewer as the arm gets longer.
    let rear = piston_range(game, pos, dir);
    if rear > 0 {
        let dim = game.dim.id().to_string();
        game.native_set_block(&dim, pcell(pos, dir, -rear), BlockStateId(0), 3);
    }
    true
}

// The head comes one block back (a sticky piston brings what is attached to it).
fn piston_retract(game: &mut Game<'_>, pos: [i32; 3], dir: [i32; 3], ext: i32, sticky: bool) -> bool {
    let old = pcell(pos, dir, ext);
    let mut list: Vec<([i32; 3], String)> = Vec::new();
    if sticky {
        match piston_collect(game, pcell(pos, dir, ext + 1), dir, false) {
            Ok(l) => list = l,
            Err(_) => return false,
        }
    }
    let dim = game.dim.id().to_string();
    let face = dir_name(dir);
    let kind = if sticky { "sticky" } else { "normal" };
    game.native_set_block(&dim, old, BlockStateId(0), 3);
    if !piston_move(game, list, neg(dir)) {
        piston_put(game, old, PISTON_HEAD, &[("facing", face), ("type", kind)]);
        return false;
    }
    if ext >= 2 {
        piston_put(game, pcell(pos, dir, ext - 1), PISTON_HEAD, &[("facing", face), ("type", kind)]);
    }
    // the pole that left the back comes home to it
    let rear = piston_range(game, pos, dir);
    let home = pcell(pos, dir, -(rear + 1));
    if rear < PISTON_MAX_POLES && piston_free(game, home) {
        piston_put(game, home, PISTON_POLE, &[("facing", face)]);
    }
    true
}

// ---- the blocks a piston pushes or pulls glide with its head ----
// They are taken out of the world into the piston (as a bearing does with its contraption), drawn moving with the
// head, and put down again one block on, or back where they were if the head turns round first.
fn piston_has_pc(nbt: &Compound) -> bool {
    !get_text(nbt, "pcb").is_empty()
}

fn piston_room(game: &Game<'_>, list: &[([i32; 3], String)], step: [i32; 3]) -> bool {
    let cells: HashSet<[i32; 3]> = list.iter().map(|(p, _)| *p).collect();
    list.iter().all(|(p, _)| {
        let q = add3(*p, step);
        cells.contains(&q) || piston_free(game, q)
    })
}

// sign: +1 the blocks are pushed on (they go from 0 to +1 as the head goes on), -1 they are pulled back (0 to -1)
fn piston_pc_take(game: &mut Game<'_>, pos: [i32; 3], nbt: &mut Compound, list: &[([i32; 3], String)], sign: i32) {
    let mut moved: Vec<Moved> = Vec::new();
    for (p, name) in list {
        let mut props: Vec<(String, String)> = Vec::new();
        let state = game.world.block(p[0], p[1], p[2]);
        if let Some(st) = game.pack.assets.registry.state(state) {
            for (k, v) in st.properties.iter() {
                props.push((k.to_string(), v.to_string()));
            }
        }
        moved.push(Moved { at: [p[0] - pos[0], p[1] - pos[1], p[2] - pos[2]], name: name.clone(), props });
    }
    let carried = carried_set(pos, &moved);
    let gl = glue_boxes_encode(&glue_take(game, pos, &carried));
    let bes = bearing_entities(game, pos, &moved);
    bearing_remove(game, pos, &moved);
    put_text(nbt, "pcb", &moved_encode(&moved));
    nbt.insert(JavaString::from("pbes"), Tag::Compound(bes));
    put_text(nbt, "pgl", &gl);
    put_int(nbt, "pcd", sign);
    put_int(nbt, "pidle", 0);
}

// Sets them down `shift` blocks along the piston's way from where they were taken (a taken spot gives the item).
fn piston_pc_land(game: &mut Game<'_>, pos: [i32; 3], nbt: &mut Compound, dir: [i32; 3], shift: i32) {
    let cb = get_text(nbt, "pcb");
    if cb.is_empty() {
        return;
    }
    let gl = get_text(nbt, "pgl");
    let bes = match nbt.get(&JavaString::from("pbes")) {
        Some(Tag::Compound(c)) => c.clone(),
        _ => Compound::new(),
    };
    let at = [pos[0] + dir[0] * shift, pos[1] + dir[1] * shift, pos[2] + dir[2] * shift];
    bearing_place_back(game, at, 0, &cb, 0.0, &bes);
    glue_give_back(game, at, 0, &gl, 0.0);
    put_text(nbt, "pcb", "");
    put_text(nbt, "pgl", "");
    nbt.insert(JavaString::from("pbes"), Tag::Compound(Compound::new()));
    put_int(nbt, "pcd", 0);
    put_int(nbt, "pidle", 0);
}

// The piston is broken with blocks on the way: they are put down where they were.
fn piston_release(game: &mut Game<'_>, pos: [i32; 3]) {
    let data = game.native_with_mod_block_entity(pos, |e| {
        let bes = match e.nbt.get(&JavaString::from("pbes")) {
            Some(Tag::Compound(c)) => c.clone(),
            _ => Compound::new(),
        };
        (get_text(&e.nbt, "pcb"), get_text(&e.nbt, "pgl"), bes)
    });
    let Some((cb, gl, bes)) = data else { return };
    if cb.is_empty() {
        return;
    }
    bearing_place_back(game, pos, 0, &cb, 0.0, &bes);
    glue_give_back(game, pos, 0, &gl, 0.0);
    let _ = game.native_with_mod_block_entity(pos, |e| {
        put_text(&mut e.nbt, "pcb", "");
        put_text(&mut e.nbt, "pgl", "");
        put_int(&mut e.nbt, "pcd", 0);
    });
}

fn piston_tick(game: &mut Game<'_>, pos: [i32; 3], nbt: &mut Compound, me: &Node, speed: f32) -> bool {
    if game.serving.is_none() && game.options.dedicated.is_none() {
        return false;
    }
    let dir = me.front;
    let sticky = game.native_block(pos).to_string() == "create:sticky_mechanical_piston";
    let mut ext = get_int(nbt, "pext", 0);
    let mut changed = false;
    // the blocks glide only with a pack that can hide the head (else they step as before)
    let pack_ok = game
        .pack
        .assets
        .registry
        .default_state(PISTON_HEAD)
        .and_then(|st| game.pack.assets.registry.state(st))
        .map(|st| st.properties.get("hidden").is_some())
        .unwrap_or(false)
        && game
            .pack
            .assets
            .registry
            .default_state(PISTON_POLE)
            .and_then(|st| game.pack.assets.registry.state(st))
            .map(|st| st.properties.get("hidden").is_some())
            .unwrap_or(false);
    let ext_start = ext;
    // a head or pole lost without the piston knowing (an explosion, another piston): start again
    if ext > 0
        && (game.ticks as i64 + i64::from(pos[0]) + i64::from(pos[2])).rem_euclid(10) == 0
        && !piston_intact(game, pos, dir, ext)
    {
        piston_pc_land(game, pos, nbt, dir, 0);
        piston_scan_clear(game, pos, dir);
        ext = 0;
        put_f32(nbt, "ppg", 0.0);
        changed = true;
    }
    let sign = if dir[axis_of(dir)] < 0 { -1.0 } else { 1.0 };
    let rate = (speed * sign / 512.0).clamp(-0.49, 0.49);
    // how far past the last whole block the head is, 0 to 1 (older saves kept -1 to 1)
    let mut prog = get_f32(nbt, "ppg").max(0.0);
    let was_smooth = get_int(nbt, "psm", 0) == 1;
    let had_pc = piston_has_pc(nbt);
    // pulled blocks that lost their head (it was broken and the piston reset): put them back
    if had_pc && ext == 0 && get_int(nbt, "pcd", 0) < 0 {
        piston_pc_land(game, pos, nbt, dir, 0);
        changed = true;
    }
    // whatever happens, what the piston carries is never kept out of the world for long
    if had_pc {
        let age = get_int(nbt, "pcage", 0) + 1;
        if age > 400 {
            let d = get_int(nbt, "pcd", 0);
            let shift = if d > 0 {
                if prog >= 0.5 { 1 } else { 0 }
            } else if prog >= 0.5 {
                0
            } else {
                -1
            };
            piston_pc_land(game, pos, nbt, dir, shift);
            put_int(nbt, "pcage", 0);
            changed = true;
        } else {
            put_int(nbt, "pcage", age);
        }
    }
    let mut moving = false;
    if rate != 0.0 {
        // the whole chain of poles: those behind and those already out in front
        let range = piston_range(game, pos, dir) + ext;
        prog += rate;
        if prog >= 1.0 {
            // the head is over the next whole block: blocks it was pushing are set down one on, blocks it was
            // pulling go back where they were
            let d = get_int(nbt, "pcd", 0);
            if piston_has_pc(nbt) {
                piston_pc_land(game, pos, nbt, dir, if d > 0 { 1 } else { 0 });
                changed = true;
            }
            if ext < range {
                if piston_extend(game, pos, dir, ext, sticky) {
                    ext += 1;
                    prog -= 1.0;
                    changed = true;
                } else {
                    prog = 1.0;
                }
            } else {
                prog = 0.0;
            }
        } else if prog < 0.0 {
            // the head passes back over a whole block
            let d = get_int(nbt, "pcd", 0);
            if piston_has_pc(nbt) {
                piston_pc_land(game, pos, nbt, dir, if d < 0 { -1 } else { 0 });
                changed = true;
            }
            if ext > 0 {
                // a sticky piston takes what is attached to its head along: it glides back with it
                let mut group: Vec<([i32; 3], String)> = Vec::new();
                let mut ok = true;
                if sticky && pack_ok {
                    match piston_collect(game, pcell(pos, dir, ext + 1), dir, false) {
                        Ok(l) => {
                            if piston_room(game, &l, neg(dir)) {
                                group = l;
                            } else {
                                ok = false;
                            }
                        }
                        Err(_) => ok = false,
                    }
                }
                if ok {
                    if !group.is_empty() {
                        piston_pc_take(game, pos, nbt, &group, -1);
                    }
                    if piston_retract(game, pos, dir, ext, sticky) {
                        ext -= 1;
                        prog += 1.0;
                        changed = true;
                    } else {
                        if !group.is_empty() {
                            piston_pc_land(game, pos, nbt, dir, 0);
                        }
                        prog = 0.0;
                    }
                } else {
                    prog = 0.0;
                }
            } else {
                prog = 0.0;
            }
        }
        if ext >= range && prog > 0.0 {
            prog = 0.0;
        }
        moving = (rate > 0.0 && ext < range) || (rate < 0.0 && ext > 0);
        // setting off with something in front: it is taken along with the head and glides with it
        if pack_ok && rate > 0.0 && prog > 0.0 && ext < range && !piston_has_pc(nbt) {
            let front = pcell(pos, dir, ext + 1);
            if !piston_free(game, front) {
                match piston_collect(game, front, dir, true) {
                    Ok(list) if !list.is_empty() && piston_room(game, &list, dir) => {
                        piston_pc_take(game, pos, nbt, &list, 1);
                        changed = true;
                    }
                    _ => {
                        // nothing may move it: the head stays
                        prog = 0.0;
                        moving = false;
                    }
                }
            }
        }
    } else if piston_has_pc(nbt) {
        // the piston stopped between two blocks: after three seconds what it carries is set down at the nearer
        let idle = get_int(nbt, "pidle", 0) + 1;
        if idle >= 60 {
            let d = get_int(nbt, "pcd", 0);
            let shift = if d > 0 {
                if prog >= 0.5 { 1 } else { 0 }
            } else if prog >= 0.5 {
                0
            } else {
                -1
            };
            piston_pc_land(game, pos, nbt, dir, shift);
            changed = true;
        } else {
            put_int(nbt, "pidle", idle);
        }
    }
    // The head glides (drawn by the piston, the block of the head hidden) while nothing stands in its way; with a
    // block ahead that cannot go along (an older pack) it steps from block to block as before.
    let has_pc = piston_has_pc(nbt);
    let smooth = pack_ok && prog > 0.0 && (has_pc || piston_free(game, pcell(pos, dir, ext + 1)));
    put_int(nbt, "pext", ext);
    put_f32(nbt, "ppg", prog);
    put_int(nbt, "psm", i32::from(smooth));
    put_int(nbt, "pmv", i32::from(smooth && moving));
    if smooth != was_smooth || (smooth && moving) || has_pc != had_pc {
        changed = true;
    }
    if ext >= 1 {
        piston_head_hide(game, pos, dir, ext, smooth);
    }
    let rear = piston_range(game, pos, dir);
    put_int(nbt, "prr", rear);
    // the poles are drawn gliding too while the head glides (new ones start out visible, so after a step again)
    if smooth != was_smooth || ext != ext_start {
        piston_poles_hide(game, pos, dir, ext, rear, smooth);
    }
    let pc_off = if get_int(nbt, "pcd", 0) < 0 { prog - 1.0 } else { prog };
    piston_platform(game, pos, dir, ext as f32 + prog, smooth, &get_text(nbt, "pcb"), pc_off);
    piston_show(game, pos, ext, moving);
    changed
}

// The poles stand (they still stop what hits them) but are not drawn while the piston draws the sliding chain.
fn piston_poles_hide(game: &mut Game<'_>, pos: [i32; 3], dir: [i32; 3], ext: i32, rear: i32, hide: bool) {
    let want = if hide { "true" } else { "false" };
    let mut cells: Vec<[i32; 3]> = Vec::new();
    for k in 1..=rear {
        cells.push(pcell(pos, dir, -k));
    }
    for k in 1..ext {
        cells.push(pcell(pos, dir, k));
    }
    for c in cells {
        if game.native_block(c).to_string() != PISTON_POLE {
            continue;
        }
        let same = game.native_block_property(c, "hidden").map(|v| v == want).unwrap_or(true);
        if !same {
            game.native_set_block_property(c, "hidden", want);
        }
    }
}

// The block of the head is not drawn while the piston draws the gliding head itself (it still stops what hits it).
fn piston_head_hide(game: &mut Game<'_>, pos: [i32; 3], dir: [i32; 3], ext: i32, hide: bool) {
    let c = pcell(pos, dir, ext);
    if game.native_block(c).to_string() != PISTON_HEAD {
        return;
    }
    let want = if hide { "true" } else { "false" };
    let same = game.native_block_property(c, "hidden").map(|v| v == want).unwrap_or(true);
    if !same {
        game.native_set_block_property(c, "hidden", want);
    }
}

// Solid ground for whoever stands on or leans against what the piston moves: unseen shulkers (the carrier a
// bearing's contraption uses) follow the head plate of an upward piston and every block it carries, so what glides
// keeps its collision.
fn piston_platform(game: &mut Game<'_>, pos: [i32; 3], dir: [i32; 3], e: f32, smooth: bool, pcb: &str, off: f32) {
    let dim = game.dim.id().to_string();
    let mut feet: Vec<[f64; 3]> = Vec::new();
    for p in game.native_server_players() {
        let d = [p.position[0] - f64::from(pos[0]), p.position[1] - f64::from(pos[1]), p.position[2] - f64::from(pos[2])];
        if p.dimension == dim && p.game_mode != 3 && d[0].abs() < SUPPORT_REACH && d[1].abs() < SUPPORT_REACH && d[2].abs() < SUPPORT_REACH {
            feet.push(p.position);
        }
    }
    let mut want: Vec<(usize, [f64; 3])> = Vec::new();
    if !feet.is_empty() {
        if smooth && dir == [0, 1, 0] {
            // the plate of the head
            let top = f64::from(pos[1]) + f64::from(e) + 1.0;
            let near = feet.iter().any(|f| {
                (f[0] - (f64::from(pos[0]) + 0.5)).abs() < 1.3
                    && (f[2] - (f64::from(pos[2]) + 0.5)).abs() < 1.3
                    && f[1] >= top - 0.4
                    && f[1] <= top + 1.8
            });
            if near {
                want.push((0, [f64::from(pos[0]) + 0.5, f64::from(pos[1]) + f64::from(e), f64::from(pos[2]) + 0.5]));
            }
        }
        if !pcb.is_empty() {
            let mut scored: Vec<(f64, usize, [f64; 3])> = Vec::new();
            for (i, m) in moved_decode(pcb).iter().enumerate() {
                let c = [
                    f64::from(pos[0] + m.at[0]) + 0.5 + f64::from(dir[0]) * f64::from(off),
                    f64::from(pos[1] + m.at[1]) + 0.5 + f64::from(dir[1]) * f64::from(off),
                    f64::from(pos[2] + m.at[2]) + 0.5 + f64::from(dir[2]) * f64::from(off),
                ];
                let mut best = f64::MAX;
                for f in &feet {
                    let (dx, dy, dz) = (c[0] - f[0], c[1] - (f[1] + 0.9), c[2] - f[2]);
                    best = best.min(dx * dx + dy * dy + dz * dz);
                }
                if best <= PLATFORM_RANGE * PLATFORM_RANGE {
                    scored.push((best, i + 1, [c[0], c[1] - 0.5, c[2]]));
                }
            }
            scored.sort_by(|a, b| a.0.partial_cmp(&b.0).unwrap_or(std::cmp::Ordering::Equal));
            scored.truncate(PLATFORM_MAX);
            want.extend(scored.into_iter().map(|(_, i, p)| (i, p)));
        }
    }
    let mut have: HashMap<usize, u32> = match PLATS.lock() {
        Ok(g) => g.as_ref().and_then(|m| m.get(&pos).cloned()).unwrap_or_default(),
        Err(_) => HashMap::new(),
    };
    if want.is_empty() && have.is_empty() {
        return;
    }
    let wanted: HashSet<usize> = want.iter().map(|w| w.0).collect();
    let gone: Vec<usize> = have.keys().filter(|k| !wanted.contains(k)).copied().collect();
    for k in gone {
        if let Some(id) = have.remove(&k) {
            game.native_remove_mob(&dim, id);
        }
    }
    let spawn = NativeSpawn {
        name: Some(PLATFORM_NAME.to_string()),
        no_ai: true,
        invisible: true,
        silent: true,
        invulnerable: true,
        no_gravity: true,
        ..NativeSpawn::default()
    };
    for (i, p) in &want {
        match have.get(i).copied() {
            Some(id) => {
                if !game.native_teleport_mob(&dim, id, *p) {
                    have.remove(i);
                }
            }
            None => {
                if let Some(id) = game.native_spawn_mob(&dim, "minecraft:shulker", *p, &spawn) {
                    if let Some(m) = game.mobs.iter_mut().find(|m| m.id == id) {
                        m.name_visible = false;
                    }
                    have.insert(*i, id);
                }
            }
        }
    }
    if let Ok(mut g) = PLATS.lock() {
        let map = g.get_or_insert_with(HashMap::new);
        if have.is_empty() {
            map.remove(&pos);
        } else {
            map.insert(pos, have);
        }
    }
}

// Right-clicking a piston with an empty hand: how far out it is and how far it can go.
fn piston_info(game: &mut Game<'_>, pos: [i32; 3], me: &Node) {
    let (speed, ext, prog) = game
        .native_with_mod_block_entity(pos, |e| (get_f32(&e.nbt, "speed"), get_int(&e.nbt, "pext", 0), get_f32(&e.nbt, "ppg")))
        .unwrap_or((0.0, 0, 0.0));
    let range = piston_range(game, pos, me.front) + ext;
    let out = ext as f32 + prog;
    let s = sect();
    let line = s.clone()
        + "7Piston: "
        + &s
        + "f"
        + &(speed as i32).to_string()
        + " rpm, out "
        + &((out * 10.0).round() / 10.0).to_string()
        + " of "
        + &range.to_string()
        + " blocks"
        + &s
        + "7 | poles behind: "
        + &s
        + "f"
        + &range.to_string();
    game.native_chat(&line);
}

// The piston is broken: its arm goes with it.
fn piston_removed(game: &mut Game<'_>, pos: [i32; 3], state: BlockStateId) {
    piston_release(game, pos);
    platforms_clear(game, pos);
    let dir = game.native_block_state_property(state, "facing").and_then(|v| parse_dir(&v.to_string()));
    if let Some(dir) = dir {
        piston_scan_clear(game, pos, dir);
    }
}

// A head or a pole is broken: what is beyond it comes down, and the piston behind it is at rest again.
fn piston_part_broken(game: &mut Game<'_>, pos: [i32; 3], state: BlockStateId) {
    let Some(dir) = game.native_block_state_property(state, "facing").and_then(|v| parse_dir(&v.to_string())) else { return };
    let axis = axis_of(dir);
    piston_scan_clear(game, pos, dir);
    let mut arm: Vec<[i32; 3]> = Vec::new();
    for k in 1..=(PISTON_MAX_POLES + 1) {
        let c = pcell(pos, dir, -k);
        if pole_aligned(game, c, axis) {
            arm.push(c);
            continue;
        }
        let is_piston = matches!(kind_of(&game.native_block(c).to_string()), Some(Kind::Piston));
        let same = game.native_block_property(c, "facing").and_then(|v| parse_dir(&v)) == Some(dir);
        if is_piston && same {
            let dim = game.dim.id().to_string();
            for a in arm {
                game.native_set_block(&dim, a, BlockStateId(0), 3);
            }
            let _ = game.native_with_mod_block_entity(c, |e| {
                put_int(&mut e.nbt, "pext", 0);
                put_f32(&mut e.nbt, "ppg", 0.0);
            });
            piston_show(game, c, 0, false);
        }
        break;
    }
}

// A pole against the back of a piston or the end of another pole takes its direction; elsewhere it stands out
// of the side it is put on.
fn pole_placement(level: &GameLevel<'_>, state: BlockStateId, context: &PlacementContext, answer: &mut Option<Option<BlockStateId>>) {
    let normal = context.face.normal();
    let back = BlockPos::new(context.pos.x - normal[0], context.pos.y - normal[1], context.pos.z - normal[2]);
    let st = level.block_state(back);
    let bname = level.facts.get(st).name.to_string();
    let mut facing = normal;
    if matches!(kind_of(&bname), Some(Kind::Piston)) || bname == PISTON_POLE {
        if let Some(f) = level.registry.state(st).and_then(|s| s.properties.get("facing")).and_then(|v| parse_dir(v)) {
            if axis_of(f) == axis_of(normal) {
                facing = f;
            }
        }
    }
    *answer = Some(level.native_state_with_property(state, "facing", dir_name(facing)));
}


mod tests {
    use super::*;

    fn node(kind: Kind, axis: usize) -> Node {
        Node::new(kind, axis, [0; 3])
    }
    fn cog(axis: usize) -> Node {
        node(Kind::Cogwheel, axis)
    }
    fn shaft(axis: usize) -> Node {
        node(Kind::Shaft, axis)
    }

    #[test]
    fn shafts_chain_along_their_axis_only() {
        assert_eq!(link(&shaft(0), [1, 0, 0], &shaft(0)), Some(1.0));
        assert_eq!(link(&shaft(0), [0, 1, 0], &shaft(0)), None);
        assert_eq!(link(&shaft(0), [1, 0, 0], &shaft(1)), None);
    }

    #[test]
    fn small_cogs_mesh_in_plane_and_reverse() {
        assert_eq!(link(&cog(1), [1, 0, 0], &cog(1)), Some(-1.0));
        assert_eq!(link(&cog(1), [0, 1, 0], &cog(1)), Some(1.0)); // stacked on the shaft
        assert_eq!(link(&cog(1), [1, 0, 0], &cog(0)), None);
        assert_eq!(link(&cog(1), [1, 0, 1], &cog(1)), None); // diagonal small cogs do not mesh
    }

    #[test]
    fn small_and_large_mesh_diagonally_two_to_one() {
        let large = node(Kind::LargeCogwheel, 1);
        assert_eq!(link(&cog(1), [1, 0, 1], &large), Some(-2.0));
        assert_eq!(link(&large, [-1, 0, -1], &cog(1)), Some(-0.5));
        assert_eq!(link(&cog(1), [1, 0, 0], &large), None); // side by side does not mesh
    }

    #[test]
    fn large_cogs_mesh_at_right_angles() {
        let up = node(Kind::LargeCogwheel, 1);
        let east = node(Kind::LargeCogwheel, 0);
        assert_eq!(link(&up, [1, 1, 0], &east), Some(1.0));
        assert_eq!(link(&up, [-1, 1, 0], &east), Some(-1.0));
        assert_eq!(link(&up, [1, 0, 1], &up), None); // same axis: no
    }

    #[test]
    fn motor_feeds_the_shaft_in_front_only() {
        let motor = Node::new(Kind::Motor, 0, [1, 0, 0]);
        assert_eq!(link(&shaft(0), [-1, 0, 0], &motor), Some(1.0));
        assert_eq!(link(&shaft(0), [1, 0, 0], &motor), None);
    }

    #[test]
    fn crank_and_drill_take_a_shaft_at_their_back() {
        let crank = Node::new(Kind::Crank, 1, [0, 1, 0]);
        // a crank facing up has its shaft end down: a shaft below it joins, one above does not
        assert_eq!(link(&shaft(1), [0, 1, 0], &crank), Some(1.0)); // crank above the shaft
        assert_eq!(link(&shaft(1), [0, -1, 0], &crank), None); // crank below the shaft
        assert_eq!(link(&crank, [0, -1, 0], &shaft(1)), Some(1.0));
        let drill = Node::new(Kind::Drill, 2, [0, 0, -1]);
        assert_eq!(link(&drill, [0, 0, 1], &shaft(2)), Some(1.0));
        assert_eq!(link(&drill, [0, 0, -1], &shaft(2)), None);
    }

    #[test]
    fn press_takes_a_shaft_along_its_facing() {
        let press = Node::new(Kind::Press, 2, [0, 0, -1]);
        assert_eq!(link(&press, [0, 0, 1], &shaft(2)), Some(1.0));
        assert_eq!(link(&press, [0, 0, -1], &shaft(2)), Some(1.0));
        assert_eq!(link(&press, [1, 0, 0], &shaft(0)), None);
    }

    #[test]
    fn gearbox_outputs() {
        // input from the west (src = west): east is straight through (reversed), north/south are side outputs
        let west = [-1, 0, 0];
        assert_eq!(gearbox_mod(west, [-1, 0, 0]), 1.0);
        assert_eq!(gearbox_mod(west, [1, 0, 0]), -1.0);
        assert_eq!(gearbox_mod(west, [0, 0, 1]), 1.0);
        assert_eq!(gearbox_mod(west, [0, 0, -1]), -1.0);
        assert_eq!(gearbox_mod([0; 3], [1, 0, 0]), 1.0);
    }

    #[test]
    fn gearbox_has_ports_across_its_axis() {
        let gb = node(Kind::Gearbox, 1);
        assert!(gb.has_end([1, 0, 0]));
        assert!(gb.has_end([0, 0, -1]));
        assert!(!gb.has_end([0, 1, 0]));
    }

    #[test]
    fn chain_drives_link_along_their_chain_only() {
        let mut a = node(Kind::Chain, 1);
        let mut b = node(Kind::Chain, 1);
        a.first = true;
        b.first = true;
        // axis y, first coordinate across it is x (the lower of x and z)
        assert_eq!(link(&a, [1, 0, 0], &b), Some(1.0));
        assert_eq!(link(&a, [0, 0, 1], &b), None);
        b.first = false;
        assert_eq!(link(&a, [1, 0, 0], &b), None);
        // facing each other along the shaft: they link through the shaft ends
        b.first = true;
        assert!(link(&a, [0, 1, 0], &b).is_some());
        // a drive facing another one with its shaft end against a chain side does not link
        let mut c = node(Kind::Chain, 0);
        c.first = true;
        assert_eq!(link(&a, [1, 0, 0], &c), None);
    }

    #[test]
    fn chain_drives_with_different_shafts_link_on_one_line() {
        // axis y with its chain along x, axis z with its chain along x as well: they link along x
        let mut a = node(Kind::Chain, 1);
        a.first = true;
        let mut b = node(Kind::Chain, 2);
        b.first = true;
        assert_eq!(a.chain_axis(), 0);
        assert_eq!(b.chain_axis(), 0);
        assert_eq!(link(&a, [1, 0, 0], &b), Some(1.0));
        assert_eq!(link(&b, [-1, 0, 0], &a), Some(1.0));
        // the line of b turned away: no link
        b.first = false;
        assert_eq!(link(&a, [1, 0, 0], &b), None);
    }

    #[test]
    fn pressing_recipes() {
        assert_eq!(pressing("minecraft:iron_ingot"), Some("create:iron_sheet"));
        assert_eq!(pressing("minecraft:sugar_cane"), Some("minecraft:paper"));
        assert_eq!(pressing("minecraft:dirt"), None);
    }

    #[test]
    fn funnels_are_told_apart_and_face_the_right_way() {
        assert_eq!(funnel_brass("create:andesite_funnel"), Some(false));
        assert_eq!(funnel_brass("create:brass_funnel"), Some(true));
        assert_eq!(funnel_brass("create:basin"), None);
        assert_eq!(direction_of([0, 1, 0]), Direction::Up);
        assert_eq!(direction_of([0, 0, -1]), Direction::North);
        assert_eq!(direction_of(neg([1, 0, 0])), Direction::West);
    }

    #[test]
    fn a_basin_bag_fills_in_stacks_of_64() {
        let mut bag: Vec<(String, u32)> = Vec::new();
        assert_eq!(bag_add(&mut bag, "minecraft:copper_ingot", 40), 40);
        assert_eq!(bag_add(&mut bag, "minecraft:copper_ingot", 40), 40);
        assert_eq!(bag.len(), 2);
        assert_eq!(bag_total(&bag, "minecraft:copper_ingot"), 80);
        bag_take(&mut bag, "minecraft:copper_ingot", 70);
        assert_eq!(bag_total(&bag, "minecraft:copper_ingot"), 10);
        assert_eq!(bag.len(), 1);
        // nine stacks at most
        let mut full: Vec<(String, u32)> = Vec::new();
        for i in 0..BASIN_SLOTS {
            full.push((i.to_string(), 64));
        }
        assert_eq!(bag_add(&mut full, "minecraft:stone", 5), 0);
    }

    #[test]
    fn brass_needs_heat_and_room() {
        let inb = vec![("minecraft:copper_ingot".to_string(), 3), ("create:zinc_ingot".to_string(), 1)];
        let empty: Vec<(String, u32)> = Vec::new();
        assert!(find_mixing(&inb, &empty, ("", 0), 0).is_none());
        let r = find_mixing(&inb, &empty, ("", 0), 1).expect("brass");
        assert_eq!(r.outputs, vec![("create:brass_ingot", 2)]);
        // nothing to mix without the zinc
        let only = vec![("minecraft:copper_ingot".to_string(), 3)];
        assert!(find_mixing(&only, &empty, ("", 0), 1).is_none());
        // no room for the result
        let mut full: Vec<(String, u32)> = Vec::new();
        for i in 0..BASIN_SLOTS {
            full.push((i.to_string(), 64));
        }
        assert!(find_mixing(&inb, &full, ("", 0), 1).is_none());
    }

    #[test]
    fn fluid_recipes_need_their_fluid_and_heat() {
        let empty: Vec<(String, u32)> = Vec::new();
        let flour = vec![("create:wheat_flour".to_string(), 1)];
        assert!(find_mixing(&flour, &empty, ("", 0), 0).is_none());
        assert!(find_mixing(&flour, &empty, ("water", 500), 0).is_none());
        let r = find_mixing(&flour, &empty, ("water", 1000), 0).expect("dough");
        assert_eq!(r.outputs, vec![("create:dough", 1)]);
        let cobble = vec![("minecraft:cobblestone".to_string(), 1)];
        assert!(find_mixing(&cobble, &empty, ("", 0), 1).is_none());
        let r = find_mixing(&cobble, &empty, ("lava", 100), 2).expect("lava");
        assert_eq!(r.fluid_out, Some(("lava", 50)));
        assert!(find_mixing(&cobble, &empty, ("water", 100), 2).is_none());
    }

    #[test]
    fn a_chain_turns_towards_a_neighbour() {
        // axis y: across it x is first, z is second
        assert!(chain_first_towards(1, 0));
        assert!(!chain_first_towards(1, 2));
        // axis x: y is first
        assert!(chain_first_towards(0, 1));
        assert!(!chain_first_towards(0, 2));
    }

    #[test]
    fn chain_axis_follows_the_lower_axis_first() {
        let mut c = node(Kind::Chain, 1);
        c.first = true;
        assert_eq!(c.chain_axis(), 0);
        c.first = false;
        assert_eq!(c.chain_axis(), 2);
        let mut d = node(Kind::Chain, 0);
        d.first = true;
        assert_eq!(d.chain_axis(), 1);
    }

    #[test]
    fn belt_pieces_pass_rotation_along_the_belt() {
        let mut a = Node::new(Kind::Belt, 0, [1, 0, 0]);
        let mut b = Node::new(Kind::Belt, 0, [1, 0, 0]);
        a.shaft = true;
        b.shaft = false;
        assert_eq!(link(&a, [1, 0, 0], &b), Some(1.0));
        assert_eq!(link(&b, [-1, 0, 0], &a), Some(1.0));
        assert_eq!(link(&a, [0, 0, 1], &b), None);
        // a pulley piece takes a shaft across the belt, a middle piece does not
        assert!(a.has_end([0, 0, 1]));
        assert!(!b.has_end([0, 0, 1]));
        let s = node(Kind::Shaft, 2);
        assert_eq!(link(&a, [0, 0, 1], &s), Some(1.0));
    }

    #[test]
    fn clutch_lets_go_and_gearshift_reverses_while_powered() {
        let mut clutch = node(Kind::Clutch, 0);
        assert!(clutch.has_end([1, 0, 0]));
        clutch.powered = true;
        assert!(!clutch.has_end([1, 0, 0]));
        let mut shift = node(Kind::Gearshift, 0);
        shift.src = [-1, 0, 0];
        assert_eq!(shift_mod(&shift, [1, 0, 0]), 1.0);
        shift.powered = true;
        assert_eq!(shift_mod(&shift, [1, 0, 0]), -1.0);
        assert_eq!(shift_mod(&shift, [-1, 0, 0]), 1.0);
        assert_eq!(link(&shaft(0), [-1, 0, 0], &shift), Some(-1.0));
    }

    #[test]
    fn belt_items_survive_a_round_trip() {
        let mut c = Compound::new();
        let items = vec![
            BeltItem { item: "minecraft:iron_ingot".to_string(), count: 3, p: 0.25, moving: false, pt: 0, pm: 0 },
            BeltItem { item: "create:pulp".to_string(), count: 1, p: 0.75, moving: false, pt: 0, pm: 0 },
        ];
        belt_store(&mut c, &items);
        let back = belt_items(&c);
        assert_eq!(back.len(), 2);
        assert_eq!(back[0].item, "minecraft:iron_ingot");
        assert_eq!(back[0].count, 3);
        assert!((back[1].p - 0.75).abs() < 1e-6);
        belt_store(&mut c, &[]);
        assert!(belt_items(&c).is_empty());
    }

    #[test]
    fn belt_free_spots_keep_a_gap() {
        assert_eq!(belt_free_spot(&[]), Some(0.5));
        let one = vec![BeltItem { item: "a".to_string(), count: 1, p: 0.5, moving: false, pt: 0, pm: 0 }];
        assert_eq!(belt_free_spot(&one), Some(0.25));
        let full: Vec<BeltItem> = (0..BELT_MAX).map(|i| BeltItem { item: "a".to_string(), count: 1, p: i as f32, moving: false, pt: 0, pm: 0 }).collect();
        assert_eq!(belt_free_spot(&full), None);
    }

    #[test]
    fn valve_turns_across_its_pipe() {
        assert_eq!(valve_axis(0, true), 1);
        assert_eq!(valve_axis(0, false), 2);
        assert_eq!(valve_axis(1, true), 0);
        assert_eq!(valve_axis(2, false), 1);
        for pipe in 0..3 {
            assert_ne!(valve_axis(pipe, true), pipe);
            assert_ne!(valve_axis(pipe, false), pipe);
            assert_ne!(valve_axis(pipe, true), valve_axis(pipe, false));
        }
    }

    #[test]
    fn pump_and_valve_shafts() {
        let pump = Node::new(Kind::Pump, 2, [0, 0, -1]);
        assert!(!pump.has_end([0, 0, 1]));
        assert!(!pump.has_end([0, 0, -1]));
        assert!(!pump.has_end([1, 0, 0]));
        // a pump meshes like a small cogwheel on the same axis, side by side
        assert_eq!(link(&pump, [1, 0, 0], &cog(2)), Some(-1.0));
        assert_eq!(link(&cog(2), [-1, 0, 0], &pump), Some(-1.0));
        assert_eq!(link(&pump, [0, 0, 1], &cog(2)), None);
        assert_eq!(link(&pump, [1, 1, 0], &node(Kind::LargeCogwheel, 2)), Some(-2.0));
        let valve = Node::new(Kind::Valve, valve_axis(0, true), [1, 0, 0]);
        assert!(valve.has_end([0, 1, 0]));
        assert!(!valve.has_end([1, 0, 0]));
        let handle = Node::new(Kind::Handle, 1, [0, 1, 0]);
        assert_eq!(link(&shaft(1), [0, 1, 0], &handle), Some(1.0));
        assert_eq!(Kind::Pump.impact() * 16, 64);
    }

    #[test]
    fn buckets_and_fluids_match() {
        assert_eq!(bucket_fluid("minecraft:water_bucket"), Some("water"));
        assert_eq!(fluid_bucket("lava"), Some("minecraft:lava_bucket"));
        assert_eq!(fluid_bucket("steam"), None);
        assert_eq!(DIRS[3], [0, 0, 1]);
        for i in 0..6 {
            assert_eq!(DIRS[i ^ 1], neg(DIRS[i]));
        }
    }

    #[test]
    fn fluid_survives_a_round_trip() {
        let mut c = Compound::new();
        fluid_put(&mut c, "water", 1500);
        assert_eq!(get_text(&c, "fl"), "water");
        assert_eq!(get_int(&c, "fa", 0), 1500);
        fluid_put(&mut c, "water", 0);
        assert_eq!(get_text(&c, "fl"), "");
        assert_eq!(get_int(&c, "fa", 0), 0);
    }

    #[test]
    fn hose_pulley_ports() {
        let hose = Node::new(Kind::Hose, axis_of(cw([0, 0, -1])), [0, 0, -1]);
        // facing north: shaft on the east side, rotation axis x
        assert_eq!(cw([0, 0, -1]), [1, 0, 0]);
        assert!(hose.has_end([1, 0, 0]));
        assert!(!hose.has_end([-1, 0, 0]));
        assert!(!hose.has_end([0, 0, -1]));
        assert_eq!(cw([1, 0, 0]), [0, 0, 1]);
        assert_eq!(cw([0, 0, 1]), [-1, 0, 0]);
        assert_eq!(cw([-1, 0, 0]), [0, 0, -1]);
        assert_eq!(link(&shaft(0), [-1, 0, 0], &hose), Some(1.0));
    }

    #[test]
    fn stress_units() {
        assert_eq!(Kind::Crank.capacity(32.0), 256);
        assert_eq!(Kind::Wheel.capacity(8.0), 256);
        assert_eq!(Kind::LargeWheel.capacity(4.0), 512);
        assert_eq!(Kind::Motor.capacity(1.0), 16384);
        assert_eq!(Kind::Press.impact() * 32, 256);
        assert_eq!(Kind::Windmill.capacity(16.0), 8192);
        assert_eq!(Kind::Bearing.impact() * 16, 64);
    }

    #[test]
    fn four_quarter_turns_come_home() {
        for axis in 0..3 {
            let v = [1, 2, 3];
            assert_eq!(turn(v, axis, 4), v);
            assert_eq!(turn(turn(v, axis, 1), axis, 3), v);
            assert_eq!(turn(v, axis, 2), turn(turn(v, axis, 1), axis, 1));
        }
        assert_eq!(quarter([1, 0, 0], 1), [0, 0, -1]);
        assert_eq!(turn([0, 0, 1], 1, 1), [1, 0, 0]);
    }

    #[test]
    fn carried_blocks_survive_their_text() {
        let list = vec![
            Moved { at: [0, 1, 0], name: "create:white_sail".to_string(), props: vec![("facing".to_string(), "up".to_string())] },
            Moved { at: [-2, 0, 3], name: "minecraft:oak_planks".to_string(), props: Vec::new() },
        ];
        assert_eq!(moved_decode(&moved_encode(&list)), list);
    }

    #[test]
    fn turned_blocks_turn_their_facing_and_axis() {
        let props = vec![("facing".to_string(), "east".to_string()), ("axis".to_string(), "x".to_string())];
        let out = turned_props(&props, 1, 1);
        assert_eq!(out[0].1, "north");
        assert_eq!(out[1].1, "z");
    }

    #[test]
    fn glue_boxes_hold_their_blocks_and_turn_with_them() {
        let b = GlueBox::new([3, 1, 0], [1, 2, 2]);
        assert_eq!(b.min, [1, 1, 0]);
        assert_eq!(b.max, [3, 2, 2]);
        assert!(b.has([2, 2, 1]) && !b.has([4, 1, 1]));
        assert!(glued(&[b], [1, 1, 0], [2, 1, 0]));
        assert!(!glued(&[b], [3, 1, 0], [4, 1, 0]));
        let t = b.turned(1, 1);
        assert_eq!(t.min, [0, 1, -3]);
        assert_eq!(t.max, [2, 2, -1]);
        assert_eq!(glue_decode(&glue_encode(&[("minecraft:overworld".to_string(), b)])), vec![("minecraft:overworld".to_string(), b)]);
        assert_eq!(glue_boxes_decode(&glue_boxes_encode(&[b, t])), vec![b, t]);
    }

    #[test]
    fn a_player_over_a_turned_block_stands_on_it() {
        let blocks = [[2, 0, 0]];
        // not turned: the block is 2 east of the bearing, its top at 1
        assert_eq!(over_top(&blocks, 0.0, [2.5 + 0.5, 1.0, 0.5], [0, 0, 0]), Some(1));
        assert_eq!(over_top(&blocks, 0.0, [0.5, 1.0, 0.5], [0, 0, 0]), None);
        // a quarter turn about the vertical axis carries it from east to north (negative z)
        assert_eq!(over_top(&blocks, 90.0, [0.5, 1.0, -1.5], [0, 0, 0]), Some(1));
        // too far above, or below the top
        assert_eq!(over_top(&blocks, 0.0, [3.0, 4.0, 0.5], [0, 0, 0]), None);
        assert_eq!(over_top(&blocks, 0.0, [3.0, 0.2, 0.5], [0, 0, 0]), None);
    }

    #[test]
    fn a_free_turn_agrees_with_quarter_turns() {
        for axis in 0..3 {
            let v = [1.0f64, 2.0, 3.0];
            for q in 0..4 {
                let w = rot_about(v, axis, 90.0 * f64::from(q));
                let k = turn([1, 2, 3], axis, q);
                for i in 0..3 {
                    assert!((w[i] - f64::from(k[i])).abs() < 1e-9);
                }
            }
        }
    }

    #[test]
    fn actors_hurt_and_sound_as_java() {
        // 6 x 0.25^0.4 + 1 = 4.4, within 2 and 10
        assert!((actor_damage(0.25) - 4.4).abs() < 0.05);
        assert_eq!(actor_damage(0.0001), 2.0);
        assert_eq!(actor_damage(1000.0), 10.0);
        // a drill at the east side of a bearing, facing east, moving north when the contraption turns a little
        let m = Moved { at: [3, 0, 0], name: DRILL_BLOCK.to_string(), props: vec![("facing".to_string(), "east".to_string())] };
        let look = actor_look(&m, [0, 64, 0], 1, 90.0, 85.0);
        assert!(look.is_some());
    }

    #[test]
    fn actors_break_at_the_speed_java_gives_them() {
        // 0.25 blocks a tick: 1000 x 0.25 + 100 = 350, in steps of 100 = 300, over 500
        assert!((actor_break_speed(0.25) - 0.6).abs() < 1e-6);
        // too slow to count
        assert_eq!(actor_anim_speed(0.001), 0.0);
        assert!((actor_break_speed(0.001) - 1.0 / 128.0).abs() < 1e-9);
        // the top is 16
        assert_eq!(actor_break_speed(100.0), 16.0);
        assert!(no_collision("minecraft:short_grass") && !no_collision("minecraft:grass_block"));
        assert!(falling_block("minecraft:red_sand") && !falling_block("minecraft:sandstone"));
    }

    #[test]
    fn plates_run_out_by_the_square_of_their_way() {
        assert_eq!(psi_out(0, 200), 0.0);
        assert_eq!(psi_out(4, 200), 1.0);
        assert_eq!(psi_out(2, 200), 0.25);
        let list = vec![(3usize, 2, 150), (7, 4, 100)];
        assert_eq!(psx_decode(&psx_encode(&list)), list);
    }

    #[test]
    fn windmills_turn_faster_with_more_sails() {
        let mut n = Compound::new();
        assert_eq!(windmill_rpm(&n), 0.0);
        put_int(&mut n, "run", 1);
        put_int(&mut n, "sails", 3);
        assert_eq!(windmill_rpm(&n), 1.0);
        put_int(&mut n, "sails", 40);
        assert_eq!(windmill_rpm(&n), 5.0);
        put_int(&mut n, "sails", 4000);
        assert_eq!(windmill_rpm(&n), 16.0);
    }

    #[test]
    fn the_slider_and_buttons_are_found_where_they_are_drawn() {
        assert_eq!(hit([SLIDER_X, 60.0]), Some(1000));
        assert_eq!(hit([SLIDER_X + SLIDER_W / 2.0, 60.0]), Some(1256));
        assert_eq!(hit([SLIDER_X + SLIDER_W, 60.0]), Some(1512));
        assert_eq!(hit([SLIDER_X + SLIDER_W, 30.0]), Some(1513));
        assert_eq!(hit([20.0, 45.0]), Some(20));
        assert_eq!(hit([20.0, 60.0]), Some(21));
        assert_eq!(hit([0.0, 0.0]), None);
        assert_eq!(rpm_at(SLIDER_X + SLIDER_W / 4.0, 30.0), -64);
        assert_eq!(rpm_at(SLIDER_X + SLIDER_W / 4.0, 60.0), 64);
    }

    #[test]
    fn looking_direction_follows_yaw_and_pitch() {
        assert_eq!(nearest_looking(0.0, 0.0), [0, 0, 1]);
        assert_eq!(nearest_looking(-90.0, 0.0), [1, 0, 0]);
        assert_eq!(nearest_looking(0.0, 90.0), [0, -1, 0]);
    }
}
