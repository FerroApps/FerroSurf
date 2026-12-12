//! Styles FerroSurf adds to every page so dark mode on web pages behaves like other browsers.
//!
//! Servo's style engine resolves system colours (`Canvas`, `CanvasText`, `Field`, ...) for
//! `color-scheme: normal` from the user's `prefers-color-scheme`, while its canvas stays
//! white. With "dark mode on web pages" on, every page that never opted into dark mode drew
//! light `CanvasText` on white: invisible text. Browsers treat `normal` as the page's
//! `<meta name="color-scheme">`, or light without one.
//!
//! - [`USER_STYLESHEET`] (user origin) makes the default light; any `color-scheme` the page
//!   declares in CSS wins over it (author origin beats user origin).
//! - Servo does not feed `<meta name="color-scheme">` into CSS, so [`META_COLOR_SCHEME_JS`]
//!   copies it into an author-origin rule placed before the page's own styles.

use std::rc::Rc;

use servo::UserContentManager;
use servo::user_contents::{UserScript, UserStyleSheet};
use url::Url;

/// User-origin default: pages that declare nothing use light system colours.
pub const USER_STYLESHEET: &str = ":root { color-scheme: light; }\n";

/// Applies the page's `<meta name="color-scheme">` as the root `color-scheme`.
pub const META_COLOR_SCHEME_JS: &str = include_str!("web_style/meta_color_scheme.js");

/// Install the stylesheet and the meta script. Call before any page loads: Servo applies user
/// content to pages loaded afterwards.
pub fn install(ucm: &UserContentManager) {
    if let Ok(url) = Url::parse("ferro://user-agent/ferrosurf.css") {
        ucm.add_stylesheet(Rc::new(UserStyleSheet::new(
            USER_STYLESHEET.to_string(),
            url,
        )));
    }
    ucm.add_script(Rc::new(UserScript::new(
        META_COLOR_SCHEME_JS.to_string(),
        None,
    )));
}
