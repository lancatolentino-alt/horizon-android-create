fn create_screen_char_typed_pre(
    screen: &crate::game::native_hooks::NativeScreenView<'_>,
    c: char,
    canceled: &mut bool,
) {
    crate::game::create_kinetics::char_typed(screen.menu, c, canceled);
}
