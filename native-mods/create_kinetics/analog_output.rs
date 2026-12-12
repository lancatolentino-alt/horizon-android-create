fn create_analog_output(level: &crate::game::GameLevel<'_>, state: horizon_world::registry::BlockStateId, output: &mut i32) {
    crate::game::create_kinetics::analog_output(level, state, output);
}
