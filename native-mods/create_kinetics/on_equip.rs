fn create_on_equip(
    game: &mut crate::game::Game<'_>,
    slot: &str,
    new: Option<&horizon_client::items::ItemStack>,
) {
    crate::game::create_kinetics::on_equip(game, slot, new);
}
