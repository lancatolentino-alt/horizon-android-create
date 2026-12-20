fn create_block_signal(
    level: &crate::game::GameLevel<'_>,
    state: horizon_world::registry::BlockStateId,
    pos: horizon_core::position::BlockPos,
    face: horizon_core::geometry::Direction,
    direct: bool,
    signal: &mut i32,
) {
    // the upload's own blocks (redstone link, analog lever, ...), then the port's (lamp, contact, diodes, panels, ...)
    crate::game::create_kinetics::block_signal(level, state, face, direct, signal);
    crate::game::create_kinetics::block_signal_at(level, state, pos, face, direct, signal);
}
