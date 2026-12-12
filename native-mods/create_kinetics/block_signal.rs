fn create_block_signal(
    level: &crate::game::GameLevel<'_>,
    state: horizon_world::registry::BlockStateId,
    face: horizon_core::geometry::Direction,
    direct: bool,
    signal: &mut i32,
) {
    crate::game::create_kinetics::block_signal(level, state, face, direct, signal);
}
