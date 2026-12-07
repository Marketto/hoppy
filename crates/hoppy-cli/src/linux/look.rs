//! Dark mode and high contrast of the desktop, for the theme suggestion (`theme::suggest`).
//!
//! 1. The XDG Settings portal (`org.freedesktop.portal.Settings`, namespace
//!    `org.freedesktop.appearance`: `color-scheme` 1 = dark, 2 = light, 0 = no preference;
//!    `contrast` 1 = high): GNOME 42+, KDE Plasma 5.24+/6, COSMIC, XFCE/LXQt/MATE with a
//!    portal backend that implements it.
//! 2. GNOME settings (`gsettings`: `color-scheme`, the GTK theme name, high contrast): also
//!    Ubuntu's older sessions, Cinnamon, MATE, Budgie, Unity.
//! 3. KDE's `~/.config/kdeglobals` (colour scheme name, else the window background) and
//!    XFCE's `xfconf-query -c xsettings -p /Net/ThemeName`.
//!
//! Unknown = light, normal contrast. Blocking (D-Bus with a short timeout, small programs):
//! call it from a worker or before an event loop.

use std::path::Path;
use std::process::{Command, Stdio};
use std::time::Duration;

use crate::theme::{self, SystemLook};

const PORTAL: &str = "org.freedesktop.portal.Desktop";
const PORTAL_PATH: &str = "/org/freedesktop/portal/desktop";
const SETTINGS: &str = "org.freedesktop.portal.Settings";
const APPEARANCE: &str = "org.freedesktop.appearance";
/// The portal may be started on demand; never wait long for it.
const PORTAL_TIMEOUT: Duration = Duration::from_millis(1500);

/// What the portal said: `dark` = `None` when it has no preference (or no answer).
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct PortalLook {
    pub dark: Option<bool>,
    pub high_contrast: bool,
}

/// `color-scheme`: 1 prefer dark, 2 prefer light, anything else no preference.
pub fn color_scheme_dark(value: u32) -> Option<bool> {
    match value {
        1 => Some(true),
        2 => Some(false),
        _ => None,
    }
}

/// `contrast`: 1 = higher contrast.
pub fn contrast_high(value: u32) -> bool {
    value == 1
}

/// Reads one appearance key (`ReadOne`, else the older `Read` that wraps the value twice).
fn read_u32(proxy: &zbus::blocking::Proxy<'_>, key: &str) -> Option<u32> {
    use zbus::zvariant::{OwnedValue, Value};
    // `Read` wraps the value in one more variant than `ReadOne`.
    let unwrap = |v: OwnedValue| -> Option<u32> {
        let mut value: &Value<'_> = &v;
        while let Value::Value(inner) = value {
            value = inner;
        }
        match value {
            Value::U32(n) => Some(*n),
            _ => None,
        }
    };
    if let Ok(v) = proxy.call::<_, _, OwnedValue>("ReadOne", &(APPEARANCE, key)) {
        return unwrap(v);
    }
    let v: OwnedValue = proxy.call("Read", &(APPEARANCE, key)).ok()?;
    unwrap(v)
}

/// The portal's answer; `None` without a session bus or portal.
pub fn portal() -> Option<PortalLook> {
    let conn = zbus::blocking::connection::Builder::session()
        .ok()?
        .method_timeout(PORTAL_TIMEOUT)
        .build()
        .ok()?;
    let proxy = zbus::blocking::proxy::Builder::new(&conn)
        .destination(PORTAL)
        .ok()?
        .path(PORTAL_PATH)
        .ok()?
        .interface(SETTINGS)
        .ok()?
        .cache_properties(zbus::proxy::CacheProperties::No)
        .build()
        .ok()?;
    let scheme = read_u32(&proxy, "color-scheme");
    let contrast = read_u32(&proxy, "contrast");
    if scheme.is_none() && contrast.is_none() {
        return None;
    }
    Some(PortalLook {
        dark: scheme.and_then(color_scheme_dark),
        high_contrast: contrast.is_some_and(contrast_high),
    })
}

/// Output of a small program, empty on any failure.
fn output(program: &str, args: &[&str]) -> String {
    Command::new(program)
        .args(args)
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map(|o| String::from_utf8_lossy(&o.stdout).into_owned())
        .unwrap_or_default()
}

/// The value of `key` in `[group]` of an INI-style file (kdeglobals).
pub fn ini_value<'a>(text: &'a str, group: &str, key: &str) -> Option<&'a str> {
    let mut inside = false;
    for line in text.lines().map(str::trim) {
        if let Some(name) = line.strip_prefix('[').and_then(|l| l.strip_suffix(']')) {
            inside = name == group;
        } else if inside
            && let Some((k, v)) = line.split_once('=')
            && k.trim() == key
        {
            return Some(v.trim());
        }
    }
    None
}

/// KDE: dark when the colour scheme's name says so ("BreezeDark"), else when the window
/// background is dark; high contrast for the "…HighContrast…" schemes. `None` = no
/// kdeglobals colours (not a KDE user).
pub fn kde_look(kdeglobals: &str) -> Option<SystemLook> {
    let scheme = ini_value(kdeglobals, "General", "ColorScheme").unwrap_or("");
    let background = ini_value(kdeglobals, "Colors:Window", "BackgroundNormal");
    if scheme.is_empty() && background.is_none() {
        return None;
    }
    let lower = scheme.to_ascii_lowercase();
    let dark = if lower.contains("dark") {
        true
    } else if lower.contains("light") {
        false
    } else {
        background.and_then(rgb_dark).unwrap_or(false)
    };
    Some(SystemLook {
        dark,
        high_contrast: lower.contains("highcontrast") || lower.contains("high contrast"),
    })
}

/// "r,g,b" (kdeglobals colour, each 0–255) → dark when its luma is below the middle;
/// anything else (out of range, missing parts) → `None`.
pub fn rgb_dark(value: &str) -> Option<bool> {
    let parts: Vec<u8> = value
        .split(',')
        .take(3)
        .map(|p| p.trim().parse().ok())
        .collect::<Option<_>>()?;
    let [r, g, b] = parts[..] else { return None };
    let luma = u32::from(r) * 299 + u32::from(g) * 587 + u32::from(b) * 114;
    Some(luma < 128 * 1000)
}

fn desktop_is(name: &str) -> bool {
    std::env::var("XDG_CURRENT_DESKTOP")
        .unwrap_or_default()
        .split(':')
        .any(|d| d.eq_ignore_ascii_case(name))
}

/// GNOME settings: (`dark` if the scheme or the GTK theme says so; `None` when gsettings
/// knows nothing), high contrast.
fn gsettings() -> (Option<bool>, bool) {
    let get = |schema: &str, key: &str| output("gsettings", &["get", schema, key]);
    let gtk = get("org.gnome.desktop.interface", "gtk-theme");
    let scheme = get("org.gnome.desktop.interface", "color-scheme");
    let a11y = get("org.gnome.desktop.a11y.interface", "high-contrast");
    let dark = match (
        theme::gsettings_color_scheme_dark(&scheme),
        gtk.trim().is_empty(),
    ) {
        (Some(true), _) => Some(true),
        (_, false) if theme::gtk_theme_dark(&gtk) => Some(true),
        (Some(false), _) => Some(false),
        // Only a light GTK theme name: a weak "light", but still an answer.
        (None, false) => Some(false),
        (None, true) => None,
    };
    (dark, theme::gsettings_high_contrast(&a11y, &gtk))
}

/// KDE's or XFCE's own setting, on those desktops (they know better than GNOME keys left by
/// another session).
fn native_look() -> Option<SystemLook> {
    if desktop_is("KDE") {
        let path = dirs::config_dir()?.join("kdeglobals");
        return kde_look(&std::fs::read_to_string(path).ok()?);
    }
    if desktop_is("XFCE") && Path::new("/usr/bin/xfconf-query").is_file() {
        let name = output(
            "/usr/bin/xfconf-query",
            &["-c", "xsettings", "-p", "/Net/ThemeName"],
        );
        return (!name.trim().is_empty()).then(|| SystemLook {
            dark: theme::gtk_theme_dark(&name),
            high_contrast: theme::gsettings_high_contrast("", &name),
        });
    }
    None
}

/// See the module docs.
pub fn system_look() -> SystemLook {
    let portal = portal().unwrap_or_default();
    let native = native_look();
    let (gs_dark, gs_high) = match native {
        Some(_) => (None, false),
        None => gsettings(),
    };
    SystemLook {
        dark: portal
            .dark
            .or(native.map(|n| n.dark))
            .or(gs_dark)
            .unwrap_or(false),
        high_contrast: portal.high_contrast || native.is_some_and(|n| n.high_contrast) || gs_high,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn portal_values() {
        assert_eq!(color_scheme_dark(1), Some(true));
        assert_eq!(color_scheme_dark(2), Some(false));
        assert_eq!(color_scheme_dark(0), None);
        assert_eq!(color_scheme_dark(7), None);
        assert!(contrast_high(1) && !contrast_high(0));
    }

    #[test]
    fn kdeglobals() {
        let breeze_dark =
            "[General]\nColorScheme=BreezeDark\n\n[Colors:Window]\nBackgroundNormal=32,35,38\n";
        assert_eq!(
            kde_look(breeze_dark),
            Some(SystemLook {
                dark: true,
                high_contrast: false
            })
        );
        let custom = "[Colors:View]\nBackgroundNormal=255,255,255\n[Colors:Window]\nBackgroundNormal = 20, 20, 20\n[General]\nColorScheme=Mine\n";
        assert_eq!(kde_look(custom).map(|l| l.dark), Some(true));
        let light =
            "[General]\nColorScheme=BreezeLight\n[Colors:Window]\nBackgroundNormal=20,20,20\n";
        assert_eq!(kde_look(light).map(|l| l.dark), Some(false));
        let hc = "[General]\nColorScheme=BreezeHighContrast\n";
        assert_eq!(kde_look(hc).map(|l| l.high_contrast), Some(true));
        assert_eq!(kde_look("[KDE]\nSingleClick=false\n"), None);
        assert_eq!(rgb_dark("239,240,241"), Some(false));
        assert_eq!(rgb_dark("bad"), None);
        // Out of range (was a u32 overflow: a panic in debug builds): not a colour.
        assert_eq!(rgb_dark("4294967295,4294967295,4294967295"), None);
        assert_eq!(rgb_dark("256,0,0"), None);
        assert_eq!(rgb_dark("-1,0,0"), None);
        assert_eq!(rgb_dark("255,255"), None);
        assert_eq!(rgb_dark("255, 255, 255"), Some(false));
        assert_eq!(rgb_dark("0,0,0"), Some(true));
        assert_eq!(ini_value("[A]\nk=1\n[B]\nk=2\n", "B", "k"), Some("2"));
    }
}
