fn create_mouse_pressed(game: &crate::game::Game<'_>, screen: &crate::game::native_hooks::NativeScreenView<'_>, button: i32, canceled: &mut bool) {
    crate::game::create_kinetics::mouse_pressed(game, screen, button, canceled);
}
