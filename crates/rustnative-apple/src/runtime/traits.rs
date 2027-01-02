//! What the system says of itself and of the person's settings, as a
//! component reads it from its environment.

use rustnative_core::{
    Application, ColorScheme, Contrast, HostPalette, Idioms, Locale, MotionPreference, Scalar,
    WindowId, keys,
};

/// The system's settings that the environment follows.
#[derive(Debug, Clone, PartialEq)]
pub struct HostTraits {
    /// Light or dark.
    pub scheme: ColorScheme,
    /// How much larger than usual the person reads text.
    pub text_scale: Scalar,
    /// Whether the person asked for more contrast.
    pub contrast: Contrast,
    /// Whether the person asked for less motion.
    pub motion: MotionPreference,
    /// The person's language and region.
    pub locale: Locale,
    /// The system's own colours.
    pub palette: HostPalette,
}

impl HostTraits {
    /// Feeds them into `application`'s environment.
    pub fn apply(&self, application: &mut Application) {
        application.set_environment(&keys::IDIOMS, Idioms::macos());
        application.set_environment(&keys::COLOR_SCHEME, self.scheme);
        application.set_environment(&keys::TEXT_SCALE, self.text_scale);
        application.set_environment(&keys::CONTRAST, self.contrast);
        application.set_motion_preference(self.motion);
        if application.environment_for(WindowId::PRIMARY, &keys::LOCALE) != self.locale {
            application.set_locale(self.locale.clone());
        }
        application.set_host_palette(self.palette);
    }
}
