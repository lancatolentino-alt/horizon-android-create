fn create_is_signal_source(level: &crate::game::GameLevel<'_>, state: horizon_world::registry::BlockStateId, source: &mut bool) {
    crate::game::create_kinetics::is_signal_source(level, state, source);
}
