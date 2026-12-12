fn create_has_analog_output(level: &crate::game::GameLevel<'_>, state: horizon_world::registry::BlockStateId, output: &mut bool) {
    crate::game::create_kinetics::has_analog_output(level, state, output);
}
