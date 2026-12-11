//! A foreground mouse drives the same virtual pad as the keyboard.
use super::{DOWN, LEFT, LEFT_SHOULDER, PadState, RIGHT, RIGHT_SHOULDER, RIGHT_STICK, UP};
use std::collections::VecDeque;
use std::ptr;
use std::sync::{LazyLock, Mutex};
use std::time::{Duration, Instant};
use windows_sys::Win32::Foundation::{HWND, LPARAM, POINT, RECT, WPARAM};
use windows_sys::Win32::Graphics::Gdi::ClientToScreen;
use windows_sys::Win32::UI::{Input as raw, WindowsAndMessaging as wm};

/// How long a motion counts towards the stick (`VICTORY_MOUSE_WINDOW_MS`,
/// 60): at least a frame of the title's (about 50 ms at 20 FPS), or motion
/// between two of its looks is lost (40 ms before 1.12: the camera stepped).
fn motion_window() -> Duration {
    static MS: LazyLock<u64> = LazyLock::new(|| {
        victory_core::env::var("VICTORY_MOUSE_WINDOW_MS").ok().and_then(|v| v.trim().parse().ok()).filter(|&ms: &u64| (10..=200).contains(&ms)).unwrap_or(60)
    });
    Duration::from_millis(*MS)
}

/// A number from the environment, or `default`.
fn tuning(name: &str, default: f32) -> f32 {
    victory_core::env::var(name).ok().and_then(|v| v.trim().replace(',', ".").parse().ok()).filter(|v: &f32| v.is_finite() && *v >= 0.0).unwrap_or(default)
}

/// The right stick for a mouse speed of `(vx, vy)` counts a second: full
/// deflection at 800 counts a second divided by `VICTORY_MOUSE_SENS` (1).
/// Any motion starts past the title's dead zone (`VICTORY_MOUSE_DEADZONE`,
/// 0.22), and small motions count for more (`VICTORY_MOUSE_CURVE`, 0.7: the
/// power of the speed). Before 1.12 the stick was the speed alone: slow
/// motions stayed inside the dead zone and turned nothing.
fn stick(vx: f32, vy: f32) -> (f32, f32) {
    static SENS: LazyLock<f32> = LazyLock::new(|| tuning("VICTORY_MOUSE_SENS", 1.0).max(0.05));
    static DEAD: LazyLock<f32> = LazyLock::new(|| tuning("VICTORY_MOUSE_DEADZONE", 0.22).min(0.9));
    static CURVE: LazyLock<f32> = LazyLock::new(|| tuning("VICTORY_MOUSE_CURVE", 0.7).clamp(0.2, 2.0));
    let full = 800.0 / *SENS;
    let (x, y) = (vx / full, vy / full);
    let speed = (x * x + y * y).sqrt();
    if speed == 0.0 {
        return (0.0, 0.0);
    }
    let out = (*DEAD + (1.0 - *DEAD) * speed.min(1.0).powf(*CURVE)).min(1.0);
    (x / speed * out, y / speed * out)
}
const WHEEL: Duration = Duration::from_millis(100);

#[derive(Default)]
struct Mouse {
    window: usize,
    held: u16,
    absolute: Option<(usize, bool, i32, i32)>,
    motion: VecDeque<(Instant, i32, i32)>,
    wheel: Option<(Instant, u32)>,
}

impl Mouse {
    fn expire(&mut self, now: Instant) {
        while self
            .motion
            .front()
            .is_some_and(|(at, _, _)| now.duration_since(*at) >= motion_window())
        {
            self.motion.pop_front();
        }
    }

    fn absolute_motion(&mut self, device: usize, desktop: bool, x: i32, y: i32) -> (i32, i32) {
        match self.absolute.replace((device, desktop, x, y)) {
            Some((last, mode, px, py)) if last == device && mode == desktop => (x - px, y - py),
            _ => (0, 0),
        }
    }

    fn input(&mut self, now: Instant, dx: i32, dy: i32, flags: u32, data: i16) {
        self.expire(now);
        if dx != 0 || dy != 0 {
            self.motion.push_back((now, dx, dy));
        }
        // RAWMOUSE has one down/up bit pair per button in L, R, M, X1, X2 order.
        for i in 0..5 {
            if flags & (1 << (2 * i)) != 0 {
                self.held |= 1 << i;
            }
            if flags & (2 << (2 * i)) != 0 {
                self.held &= !(1 << i);
            }
        }
        if data != 0 {
            let direction = if flags & wm::RI_MOUSE_WHEEL != 0 {
                if data > 0 { UP } else { DOWN }
            } else if flags & wm::RI_MOUSE_HWHEEL != 0 {
                if data > 0 { RIGHT } else { LEFT }
            } else {
                return;
            };
            self.wheel = Some((now, direction));
        }
    }

    fn pad(&mut self, now: Instant) -> PadState {
        self.expire(now);
        // A release lost (raw input stops at a change of focus, say) left a
        // button held, and the title fired on its own: held only while
        // Windows says it is down (L, R, M, X1, X2).
        #[cfg(not(test))]
        for (i, vk) in [0x01, 0x02, 0x04, 0x05, 0x06].into_iter().enumerate() {
            // SAFETY: a plain query.
            if self.held & (1 << i) != 0 && unsafe { windows_sys::Win32::UI::Input::KeyboardAndMouse::GetAsyncKeyState(vk) } >= 0 {
                self.held &= !(1 << i);
            }
        }
        let (dx, dy) = self.motion.iter().fold((0.0, 0.0), |(x, y), &(_, a, b)| {
            (x + a as f32, y + b as f32)
        });
        let mut buttons = self
            .wheel
            .filter(|(at, _)| now.duration_since(*at) < WHEEL)
            .map_or(0, |(_, bit)| bit);
        for (mask, button) in [(4, RIGHT_STICK), (8, LEFT_SHOULDER), (16, RIGHT_SHOULDER)] {
            if self.held & mask != 0 {
                buttons |= button;
            }
        }
        let seconds = motion_window().as_secs_f32();
        let (rx, ry) = stick(dx / seconds, -dy / seconds);
        PadState {
            buttons,
            left_trigger: f32::from(self.held & 2 != 0 && !super::vehicle_mode()),
            right_trigger: f32::from(self.held & 1 != 0 && !super::vehicle_mode()),
            right_x: rx,
            right_y: ry,
            ..PadState::default()
        }
    }
}

static MOUSE: LazyLock<Mutex<Mouse>> = LazyLock::new(Mutex::default);
static ENABLED: LazyLock<bool> =
    LazyLock::new(|| victory_core::env::var_os("VICTORY_MOUSE_PAD").is_none_or(|s| s != "0"));

pub(super) fn sample() -> PadState {
    let mut mouse = super::lock(&MOUSE);
    if mouse.window == 0 || unsafe { wm::GetForegroundWindow() } as usize != mouse.window {
        return PadState::default();
    }
    let pad = mouse.pad(Instant::now());
    #[cfg(feature = "diagnostics")]
    if pad.right_x != 0.0 || pad.right_y != 0.0 {
        static TRACE: LazyLock<bool> =
            LazyLock::new(|| victory_core::env::var_os("VICTORY_MOUSE_TEST").is_some_and(|s| s == "1"));
        static SEEN: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
        if *TRACE && !SEEN.swap(true, std::sync::atomic::Ordering::Relaxed) {
            tracing::info!(
                dx = pad.right_x,
                dy = pad.right_y,
                "window mouse reached virtual gamepad"
            );
        }
    }
    pad
}

// Keep an existing registration intact. Null target routes packets to the focused window.
fn register(hwnd: HWND) -> bool {
    let size = size_of::<raw::RAWINPUTDEVICE>() as u32;
    let mut count = 0;
    if unsafe { raw::GetRegisteredRawInputDevices(ptr::null_mut(), &mut count, size) } == u32::MAX {
        return false;
    }
    if count > 0 {
        let mut devices = vec![raw::RAWINPUTDEVICE::default(); count as usize];
        let n =
            unsafe { raw::GetRegisteredRawInputDevices(devices.as_mut_ptr(), &mut count, size) };
        if n == u32::MAX {
            return false;
        }
        if let Some(old) = devices[..n as usize]
            .iter()
            .find(|d| d.usUsagePage == 1 && d.usUsage == 2)
        {
            return old.hwndTarget.is_null() || old.hwndTarget == hwnd;
        }
    }
    let device = raw::RAWINPUTDEVICE {
        usUsagePage: 1,
        usUsage: 2,
        dwFlags: 0,
        hwndTarget: ptr::null_mut(),
    };
    unsafe { raw::RegisterRawInputDevices(&device, 1, size) != 0 }
}

/// Hides the pointer while the window's mouse drives the pad, and shows it
/// again when it no longer does (`ShowCursor` keeps a count per thread: the
/// window's thread, which these messages come on, changes it once each way).
/// `VICTORY_MOUSE_HIDE=0`: the pointer stays.
fn hide(on: bool) {
    static HIDE: LazyLock<bool> = LazyLock::new(|| victory_core::env::var_os("VICTORY_MOUSE_HIDE").is_none_or(|s| s != "0"));
    static HIDDEN: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    if !*HIDE || HIDDEN.swap(on, std::sync::atomic::Ordering::Relaxed) == on {
        return;
    }
    unsafe {
        wm::ShowCursor(i32::from(!on));
    }
}

fn clip(hwnd: HWND) -> bool {
    let mut area = RECT::default();
    let mut origin = POINT::default();
    unsafe {
        if wm::GetClientRect(hwnd, &mut area) == 0
            || ClientToScreen(hwnd, &mut origin) == 0
            || area.right <= 0
            || area.bottom <= 0
        {
            return false;
        }
        area.left = origin.x;
        area.top = origin.y;
        area.right += origin.x;
        area.bottom += origin.y;
        wm::ClipCursor(&area) != 0
    }
}

pub(in crate::modules) fn window_message(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) {
    let toggle = msg == wm::WM_KEYDOWN && wp == 0x77 && lp & (1 << 30) == 0; // F8
    if !toggle
        && !matches!(
            msg,
            wm::WM_LBUTTONDOWN
                | wm::WM_INPUT
                | wm::WM_ACTIVATEAPP
                | wm::WM_KILLFOCUS
                | wm::WM_NCDESTROY
                | wm::WM_WINDOWPOSCHANGED
        )
    {
        return;
    }
    if !*ENABLED {
        return;
    }
    let mut mouse = super::lock(&MOUSE);
    let owner = mouse.window == hwnd as usize;
    if owner
        && (toggle
            || msg == wm::WM_KILLFOCUS
            || msg == wm::WM_NCDESTROY
            || (msg == wm::WM_ACTIVATEAPP && wp == 0))
    {
        *mouse = Mouse::default();
        unsafe {
            wm::ClipCursor(ptr::null());
        }
        hide(false);
    } else if (toggle || msg == wm::WM_LBUTTONDOWN)
        && !owner
        && unsafe { wm::GetForegroundWindow() } == hwnd
    {
        if register(hwnd) && clip(hwnd) {
            *mouse = Mouse {
                window: hwnd as usize,
                ..Mouse::default()
            };
            hide(true);
            tracing::info!("game window mouse controls active");
        }
    } else if owner
        && msg == wm::WM_WINDOWPOSCHANGED
        && unsafe { wm::GetForegroundWindow() } == hwnd
    {
        clip(hwnd);
    } else if owner && msg == wm::WM_INPUT && wp == wm::RIM_INPUT as usize {
        let mut packet = raw::RAWINPUT::default();
        let mut size = size_of_val(&packet) as u32;
        let bytes = unsafe {
            raw::GetRawInputData(
                lp as _,
                raw::RID_INPUT,
                (&raw mut packet).cast(),
                &mut size,
                size_of::<raw::RAWINPUTHEADER>() as u32,
            )
        };
        if bytes != size_of_val(&packet) as u32 || packet.header.dwType != raw::RIM_TYPEMOUSE {
            return;
        }
        let event = unsafe { packet.data.mouse };
        let buttons = unsafe { event.Anonymous.Anonymous };
        let (dx, dy) = if event.usFlags & raw::MOUSE_MOVE_ABSOLUTE == 0 {
            mouse.absolute = None;
            (event.lLastX, event.lLastY)
        } else {
            let desktop = event.usFlags & raw::MOUSE_VIRTUAL_DESKTOP != 0;
            let (w, h) = if desktop {
                (wm::SM_CXVIRTUALSCREEN, wm::SM_CYVIRTUALSCREEN)
            } else {
                (wm::SM_CXSCREEN, wm::SM_CYSCREEN)
            };
            let pixels = |v: i32, metric| {
                (i64::from(v.clamp(0, 65535))
                    * i64::from(unsafe { wm::GetSystemMetrics(metric) }.saturating_sub(1))
                    / 65535) as i32
            };
            mouse.absolute_motion(
                packet.header.hDevice as usize,
                desktop,
                pixels(event.lLastX, w),
                pixels(event.lLastY, h),
            )
        };
        mouse.input(
            Instant::now(),
            dx,
            dy,
            u32::from(buttons.usButtonFlags),
            buttons.usButtonData as i16,
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn absolute_device_changes_do_not_jump_the_camera() {
        let mut mouse = Mouse::default();
        assert_eq!(mouse.absolute_motion(1, true, 1600, 300), (0, 0));
        assert_eq!(mouse.absolute_motion(1, true, 1597, 310), (-3, 10));
        assert_eq!(mouse.absolute_motion(1, false, 300, 100), (0, 0));
        assert_eq!(mouse.absolute_motion(2, false, 40, 10), (0, 0));
    }

    #[test]
    fn relative_motion_buttons_wheel_and_release_reach_pad() {
        let mut mouse = Mouse::default();
        let now = Instant::now();
        mouse.input(
            now,
            8,
            -4,
            wm::RI_MOUSE_LEFT_BUTTON_DOWN
                | wm::RI_MOUSE_RIGHT_BUTTON_DOWN
                | wm::RI_MOUSE_MIDDLE_BUTTON_DOWN
                | wm::RI_MOUSE_BUTTON_4_DOWN
                | wm::RI_MOUSE_BUTTON_5_DOWN,
            0,
        );
        mouse.input(now, 8, -4, wm::RI_MOUSE_WHEEL, -120);
        let pad = mouse.pad(now);
        // Right and up, twice as far right as up, past the dead zone.
        assert_eq!((pad.right_trigger, pad.left_trigger), (1.0, 1.0));
        assert!(pad.right_x > 0.0 && pad.right_y > 0.0);
        assert!((pad.right_x - 2.0 * pad.right_y).abs() < 1e-4);
        assert!(pad.right_x.hypot(pad.right_y) >= 0.22);
        // A small motion turns the camera too: past the dead zone.
        let (sx, sy) = stick(10.0, 0.0);
        assert!(sx > 0.22 && sy == 0.0);
        assert_eq!(stick(0.0, 0.0), (0.0, 0.0));
        assert_eq!(
            pad.buttons,
            DOWN | RIGHT_STICK | LEFT_SHOULDER | RIGHT_SHOULDER
        );
        assert_eq!(mouse.pad(now), pad);
        let stopped = mouse.pad(now + motion_window());
        assert_eq!(
            (stopped.right_x, stopped.right_y, stopped.right_trigger),
            (0.0, 0.0, 1.0)
        );
        mouse.input(
            now + WHEEL,
            0,
            0,
            wm::RI_MOUSE_LEFT_BUTTON_UP
                | wm::RI_MOUSE_RIGHT_BUTTON_UP
                | wm::RI_MOUSE_MIDDLE_BUTTON_UP
                | wm::RI_MOUSE_BUTTON_4_UP
                | wm::RI_MOUSE_BUTTON_5_UP,
            0,
        );
        assert_eq!(mouse.pad(now + WHEEL), PadState::default());
    }
}
