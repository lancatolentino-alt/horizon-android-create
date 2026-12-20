fn create_screen_key_pressed_pre(
    screen: &crate::game::native_hooks::NativeScreenView<'_>,
    key: &str,
    canceled: &mut bool,
) {
    crate::game::create_kinetics::key_pressed(screen.menu, key, canceled);
}
