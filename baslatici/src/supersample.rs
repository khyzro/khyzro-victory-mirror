//! Scene sizes above the output. The game draws no scene larger than its
//! output, so for a scale above 1.0 it is given that larger size as its
//! output, at scale 1.0, and the picture is scaled down to the window.

/// The most pixels of a scene: the console's own 3840x2160.
const MOST: f64 = 3840.0 * 2160.0;
/// The highest scale offered, whatever the output.
const HIGHEST: f64 = 2.0;

/// Width and height of an output setting (`native`: the display's).
pub(crate) fn output_size(output: &str) -> Option<(u32, u32)> {
    let output = output.trim();
    if output.eq_ignore_ascii_case("native") || output.eq_ignore_ascii_case("auto") {
        return display_size();
    }
    let (width, height) = output.split_once(['x', 'X'])?;
    let size = (width.trim().parse().ok()?, height.trim().parse().ok()?);
    (size.0 > 0 && size.1 > 0).then_some(size)
}

/// The highest scale of `output`, in steps of 0.05: up to 3840x2160 pixels.
pub(crate) fn highest_scale((width, height): (u32, u32)) -> f64 {
    let most = (MOST / (f64::from(width) * f64::from(height))).sqrt();
    (((most + 1e-6) * 20.0).floor() / 20.0).clamp(1.0, HIGHEST)
}

/// The scene's size at `scale` of `output`, both even.
pub(crate) fn scene_size(output: (u32, u32), scale: f64) -> (u32, u32) {
    let scale = scale.min(highest_scale(output));
    let even = |side: u32| ((f64::from(side) * scale / 2.0).round() as u32) * 2;
    (even(output.0), even(output.1))
}

/// The output and scale to give the game for a scale above 1.0; `None` if
/// the settings can go to it as they are.
pub(crate) fn larger_output(output: &str, scale: &str) -> Option<String> {
    let scale: f64 = scale.trim().parse().ok().filter(|scale| *scale > 1.0)?;
    let (width, height) = scene_size(output_size(output)?, scale);
    Some(format!("{width}x{height}"))
}

/// The primary display's size in real pixels, whatever the process's DPI
/// awareness.
fn display_size() -> Option<(u32, u32)> {
    use std::ffi::c_void;
    #[link(name = "user32")]
    unsafe extern "system" {
        fn GetDC(window: *mut c_void) -> *mut c_void;
        fn ReleaseDC(window: *mut c_void, dc: *mut c_void) -> i32;
    }
    #[link(name = "gdi32")]
    unsafe extern "system" {
        fn GetDeviceCaps(dc: *mut c_void, index: i32) -> i32;
    }
    const DESKTOPVERTRES: i32 = 117;
    const DESKTOPHORZRES: i32 = 118;
    // SAFETY: the screen's device context, queried and released here.
    let (width, height) = unsafe {
        let dc = GetDC(std::ptr::null_mut());
        if dc.is_null() {
            return None;
        }
        let size = (GetDeviceCaps(dc, DESKTOPHORZRES), GetDeviceCaps(dc, DESKTOPVERTRES));
        ReleaseDC(std::ptr::null_mut(), dc);
        size
    };
    Some((u32::try_from(width).ok()?, u32::try_from(height).ok()?)).filter(|size| size.0 > 0 && size.1 > 0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scales_above_one_become_a_larger_output() {
        assert_eq!(larger_output("2560x1440", "1.5").as_deref(), Some("3840x2160"));
        assert_eq!(larger_output("2560x1440", "1.25").as_deref(), Some("3200x1800"));
        assert_eq!(larger_output("1920x1080", "2").as_deref(), Some("3840x2160"));
        for scale in ["1", "1.0", "0.5", "", "x"] {
            assert_eq!(larger_output("2560x1440", scale), None, "{scale}");
        }
        assert_eq!(larger_output("", "1.5"), None);
    }

    #[test]
    fn no_scene_is_larger_than_the_console_s() {
        assert_eq!(highest_scale((2560, 1440)), 1.5);
        assert_eq!(highest_scale((1920, 1080)), 2.0);
        assert_eq!(highest_scale((3840, 2160)), 1.0);
        assert_eq!(scene_size((2560, 1440), 2.0), (3840, 2160));
        assert_eq!(scene_size((3840, 2160), 1.5), (3840, 2160));
        let (width, height) = scene_size((3440, 1440), 2.0);
        assert!(width * height <= 3840 * 2160 && width % 2 == 0 && height % 2 == 0);
    }
}
