//! The window under everything that covers the screen for a while: popouts,
//! the launcher, the overview, the wallpaper switcher, the recording island
//! and the screenshot editor.

use gtk4 as gtk;
use gtk4_layer_shell::{Edge, KeyboardMode, Layer, LayerShell};

/// A clear, full-screen layer surface over everything, the bar included.
/// `namespace` is what Hyprland's layer rules know it by.
pub fn window(app: &gtk::Application, namespace: &str, keyboard: KeyboardMode) -> gtk::ApplicationWindow {
    let window = gtk::ApplicationWindow::builder().application(app).css_classes(["eclipse-shell"]).build();
    window.init_layer_shell();
    window.set_namespace(Some(namespace));
    window.set_layer(Layer::Overlay);
    window.set_keyboard_mode(keyboard);
    for edge in [Edge::Top, Edge::Bottom, Edge::Left, Edge::Right] {
        window.set_anchor(edge, true);
    }
    window.set_exclusive_zone(-1);
    window
}
