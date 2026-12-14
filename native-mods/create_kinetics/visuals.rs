fn create_visuals(
    game: &crate::game::Game<'_>,
    rims: &mut Vec<crate::game::native_hooks::NativeBlockRim>,
) {
    crate::game::create_kinetics::visuals(game, rims);
}
