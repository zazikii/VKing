//! Zaziki UI theme loader and reduced-motion integration.

use gtk4::prelude::*;
use gtk4::{CssProvider, STYLE_PROVIDER_PRIORITY_APPLICATION, Settings, gdk};

const ZAZIKI_CSS: &str = include_str!("../assets/zaziki-theme.css");

/// Load the single-file Zaziki UI stylesheet onto the default display.
pub fn apply_zaziki_theme() {
    if let Some(display) = gdk::Display::default() {
        let provider = CssProvider::new();
        provider.load_from_string(ZAZIKI_CSS);
        gtk4::style_context_add_provider_for_display(
            &display,
            &provider,
            STYLE_PROVIDER_PRIORITY_APPLICATION,
        );
    }
}

/// Bind the `.reduced-motion` CSS class on a root window to the system `gtk-enable-animations` setting.
pub fn bind_reduced_motion(window: &impl IsA<gtk4::Widget>) {
    let apply = {
        let win_weak = window.as_ref().downgrade();
        move |enabled: bool| {
            if let Some(w) = win_weak.upgrade() {
                if enabled {
                    w.remove_css_class("reduced-motion");
                } else {
                    w.add_css_class("reduced-motion");
                }
            }
        }
    };

    if let Some(settings) = Settings::default() {
        apply(settings.is_gtk_enable_animations());
        settings.connect_gtk_enable_animations_notify(move |s| {
            apply(s.is_gtk_enable_animations());
        });
    }
}

#[cfg(test)]
mod tests {
    use super::ZAZIKI_CSS;

    #[test]
    fn theme_css_has_no_infinite_animation() {
        // An infinite CSS animation redraws the window every frame (120 Hz) for as long as it is
        // visible, which kept VKing at ~2% CPU while idle.
        assert!(!ZAZIKI_CSS.contains("infinite"));
    }
}
