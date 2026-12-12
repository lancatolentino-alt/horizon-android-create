fn create_key(game: &mut crate::game::Game<'_>, key: &str, pressed: bool) {
    crate::game::create_kinetics::key(game, key, pressed);
}
