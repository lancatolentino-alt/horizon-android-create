fn create_panel_event(
    game: &mut crate::game::Game<'_>,
    mod_id: &str,
    event: &crate::game::native_hooks::NativePanelEvent,
) {
    crate::game::create_kinetics::panel_event(game, mod_id, event);
}
