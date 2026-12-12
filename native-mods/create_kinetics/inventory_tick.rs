fn create_inventory_tick(game: &mut crate::game::Game<'_>, slot: i32, selected: bool) {
    crate::game::create_kinetics::inventory_tick(game, slot, selected);
}
