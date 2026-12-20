fn create_left_click_block(game: &mut crate::game::Game<'_>, pos: [i32; 3], canceled: &mut bool) {
    crate::game::create_kinetics::left_click(game, pos, canceled);
}
