fn create_mouse_scrolled(game: &crate::game::Game<'_>, screen: &crate::game::native_hooks::NativeScreenView<'_>, scroll: [f64; 2], canceled: &mut bool) {
    crate::game::create_kinetics::mouse_scrolled(game, screen, scroll, canceled);
}
