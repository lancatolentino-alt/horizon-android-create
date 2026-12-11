fn create_mouse_released(game: &crate::game::Game<'_>, screen: &crate::game::native_hooks::NativeScreenView<'_>, button: i32, canceled: &mut bool) {
    crate::game::create_kinetics::mouse_released(game, screen, button, canceled);
}
