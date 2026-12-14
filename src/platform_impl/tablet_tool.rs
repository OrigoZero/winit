//! Decoding of tablet tool samples for the backends.
//!
//! Each backend reads its platform's raw values (flags, valuators, axes) and hands them here as
//! plain numbers, so the conversions are tested on every host.

#[cfg(any(x11_platform, wayland_platform, macos_platform, test))]
use crate::event::Force;
#[cfg(test)]
use crate::event::{TabletToolButton, TabletToolTilt};

/// Converts a tilt in degrees to [`TabletToolTilt`]'s whole degrees in the range of -90 to 90.
#[cfg(any(x11_platform, wayland_platform, macos_platform, test))]
pub(crate) fn tilt_degrees(degrees: f64) -> i8 {
    if degrees.is_nan() {
        return 0;
    }
    degrees.round().clamp(-90.0, 90.0) as i8
}

/// Converts a rotation in degrees to [`TabletToolData::twist`]'s whole degrees in the range of 0
/// to 359.
///
/// [`TabletToolData::twist`]: crate::event::TabletToolData::twist
#[cfg(any(windows_platform, wayland_platform, macos_platform, test))]
pub(crate) fn twist_degrees(degrees: f64) -> u16 {
    if !degrees.is_finite() {
        return 0;
    }
    (degrees.round().rem_euclid(360.0) as u16) % 360
}

/// A pressure already normalized to 0..1 by the platform, clamped to that range.
#[cfg(any(x11_platform, wayland_platform, macos_platform, test))]
pub(crate) fn normalized_force(pressure: f64) -> Force {
    Force::Normalized(if pressure.is_nan() { 0.0 } else { pressure.clamp(0.0, 1.0) })
}

/// Windows `POINTER_PEN_INFO` decoding.
#[cfg(any(windows_platform, test))]
pub(crate) mod windows {
    use crate::event::{
        Force, TabletToolButton, TabletToolButtons, TabletToolData, TabletToolKind,
        TabletToolPhase, TabletToolTilt,
    };

    // The values of the Win32 constants, which the Windows backend asserts against `windows-sys`.
    pub(crate) const POINTER_FLAG_INCONTACT: u32 = 0x4;
    pub(crate) const POINTER_FLAG_SECONDBUTTON: u32 = 0x20;
    pub(crate) const POINTER_FLAG_CANCELED: u32 = 0x8000;
    pub(crate) const POINTER_FLAG_DOWN: u32 = 0x1_0000;
    pub(crate) const POINTER_FLAG_UP: u32 = 0x4_0000;
    pub(crate) const PEN_FLAG_BARREL: u32 = 0x1;
    pub(crate) const PEN_FLAG_INVERTED: u32 = 0x2;
    pub(crate) const PEN_FLAG_ERASER: u32 = 0x4;
    pub(crate) const PEN_MASK_PRESSURE: u32 = 0x1;
    pub(crate) const PEN_MASK_ROTATION: u32 = 0x2;
    pub(crate) const PEN_MASK_TILT_X: u32 = 0x4;
    pub(crate) const PEN_MASK_TILT_Y: u32 = 0x8;

    /// The fields of one `POINTER_PEN_INFO`.
    #[derive(Clone, Copy, Debug, Default)]
    pub(crate) struct PenInfo {
        pub pointer_flags: u32,
        pub pen_flags: u32,
        pub pen_mask: u32,
        pub pressure: u32,
        pub rotation: u32,
        pub tilt_x: i32,
        pub tilt_y: i32,
    }

    /// The phase of a `WM_POINTERDOWN` / `WM_POINTERUPDATE` / `WM_POINTERUP` frame.
    pub(crate) fn phase(pointer_flags: u32) -> TabletToolPhase {
        if pointer_flags & POINTER_FLAG_CANCELED != 0 {
            TabletToolPhase::Cancelled
        } else if pointer_flags & POINTER_FLAG_DOWN != 0 {
            TabletToolPhase::Down
        } else if pointer_flags & POINTER_FLAG_UP != 0 {
            TabletToolPhase::Up
        } else {
            TabletToolPhase::Moved
        }
    }

    /// The eraser end of a pen reports itself as inverted while it hovers and as erasing while
    /// it touches.
    pub(crate) fn kind(pen_flags: u32) -> TabletToolKind {
        if pen_flags & (PEN_FLAG_INVERTED | PEN_FLAG_ERASER) != 0 {
            TabletToolKind::Eraser
        } else {
            TabletToolKind::Pen
        }
    }

    pub(crate) fn data(info: &PenInfo) -> TabletToolData {
        let mut data = TabletToolData::default();

        if info.pen_mask & PEN_MASK_PRESSURE != 0 {
            // `pressure` is in the range of 0 to 1024.
            data.force = Some(Force::Normalized(f64::from(info.pressure.min(1024)) / 1024.0));
        }
        if info.pen_mask & (PEN_MASK_TILT_X | PEN_MASK_TILT_Y) != 0 {
            let axis = |mask: u32, value: i32| {
                if info.pen_mask & mask != 0 {
                    value.clamp(-90, 90) as i8
                } else {
                    0
                }
            };
            data.tilt = Some(TabletToolTilt {
                x: axis(PEN_MASK_TILT_X, info.tilt_x),
                y: axis(PEN_MASK_TILT_Y, info.tilt_y),
            });
        }
        if info.pen_mask & PEN_MASK_ROTATION != 0 {
            data.twist = Some(super::twist_degrees(f64::from(info.rotation)));
        }

        // A frame that ends contact (`POINTER_FLAG_UP`) no longer carries `INCONTACT`.
        let contact = info.pointer_flags & POINTER_FLAG_INCONTACT != 0;
        let barrel = info.pen_flags & PEN_FLAG_BARREL != 0
            || info.pointer_flags & POINTER_FLAG_SECONDBUTTON != 0;
        data.buttons = TabletToolButtons::empty()
            .with(TabletToolButton::Contact, contact)
            .with(TabletToolButton::Barrel, barrel);

        data
    }
}

/// X11 XInput2 valuator decoding.
#[cfg(any(x11_platform, test))]
pub(crate) mod x11 {
    use crate::event::{Force, TabletToolButton, TabletToolKind};

    /// The range an XInput2 valuator states for itself.
    #[derive(Clone, Copy, Debug, PartialEq)]
    pub(crate) struct ValuatorRange {
        pub min: f64,
        pub max: f64,
    }

    /// The pressure valuator's value as a [`Force::Normalized`].
    pub(crate) fn pressure(value: f64, range: ValuatorRange) -> Force {
        let span = range.max - range.min;
        let pressure = if span > 0.0 { (value - range.min) / span } else { 0.0 };
        super::normalized_force(pressure)
    }

    /// A tilt valuator's value in degrees.
    ///
    /// The Wacom and libinput drivers report tilt in degrees in a range within -90 to 90 (-64 to
    /// 63, -64 to 64), so such a range is read as degrees. Any other range is mapped linearly onto
    /// -90 to 90.
    pub(crate) fn tilt(value: f64, range: ValuatorRange) -> i8 {
        if range.min < 0.0 && range.min >= -90.0 && range.max <= 90.0 {
            return super::tilt_degrees(value);
        }
        let span = range.max - range.min;
        if span <= 0.0 {
            return 0;
        }
        super::tilt_degrees((value - range.min) / span * 180.0 - 90.0)
    }

    /// The tool button an X11 button number stands for. The scroll buttons 4 to 7 stand for none.
    ///
    /// The drivers send the tip as button 1 and the barrel buttons as 2 (lower) and 3 (upper),
    /// which the X server reads as a middle and a right click.
    pub(crate) fn button(detail: u32) -> Option<TabletToolButton> {
        match detail {
            1 => Some(TabletToolButton::Contact),
            2 => Some(TabletToolButton::Other(1)),
            3 => Some(TabletToolButton::Barrel),
            4..=7 => None,
            8 => Some(TabletToolButton::Other(3)),
            9 => Some(TabletToolButton::Other(4)),
            other => Some(TabletToolButton::Other(other.min(u16::MAX as u32) as u16)),
        }
    }

    /// The kind of tool an XInput2 slave device stands for, by its name: the Wacom driver names
    /// the eraser device `"... eraser"` and the libinput driver `"... Eraser (...)"`.
    pub(crate) fn kind(device_name: &str) -> TabletToolKind {
        if device_name.to_ascii_lowercase().contains("eraser") {
            TabletToolKind::Eraser
        } else {
            TabletToolKind::Pen
        }
    }
}

/// Wayland `zwp_tablet_tool_v2` decoding.
#[cfg(any(wayland_platform, test))]
pub(crate) mod wayland {
    use crate::event::{Force, TabletToolButton};

    const BTN_STYLUS: u32 = 0x14b;
    const BTN_STYLUS2: u32 = 0x14c;
    const BTN_STYLUS3: u32 = 0x149;

    /// `pressure` is in the range of 0 to 65535.
    pub(crate) fn pressure(pressure: u32) -> Force {
        super::normalized_force(f64::from(pressure.min(65535)) / 65535.0)
    }

    /// `slider` is in the range of -65535 to 65535.
    pub(crate) fn tangential_force(slider: i32) -> f32 {
        (slider.clamp(-65535, 65535) as f32) / 65535.0
    }

    /// The tool button a Linux input event code stands for.
    ///
    /// The lower barrel button (`BTN_STYLUS`) is a middle click and the upper one
    /// (`BTN_STYLUS2`) a right click, as on X11.
    pub(crate) fn button(code: u32) -> TabletToolButton {
        match code {
            BTN_STYLUS => TabletToolButton::Other(1),
            BTN_STYLUS2 => TabletToolButton::Barrel,
            BTN_STYLUS3 => TabletToolButton::Other(5),
            other => TabletToolButton::Other(other.min(u16::MAX as u32) as u16),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::event::{TabletToolKind, TabletToolPhase};

    #[test]
    fn degrees_are_rounded_and_bounded() {
        assert_eq!(tilt_degrees(12.4), 12);
        assert_eq!(tilt_degrees(-12.6), -13);
        assert_eq!(tilt_degrees(200.0), 90);
        assert_eq!(tilt_degrees(-200.0), -90);
        assert_eq!(tilt_degrees(f64::NAN), 0);

        assert_eq!(twist_degrees(0.0), 0);
        assert_eq!(twist_degrees(359.4), 359);
        assert_eq!(twist_degrees(359.6), 0);
        assert_eq!(twist_degrees(-90.0), 270);
        assert_eq!(twist_degrees(725.0), 5);
        assert_eq!(twist_degrees(f64::INFINITY), 0);

        assert_eq!(normalized_force(0.5), Force::Normalized(0.5));
        assert_eq!(normalized_force(1.5), Force::Normalized(1.0));
        assert_eq!(normalized_force(f64::NAN), Force::Normalized(0.0));
    }

    #[test]
    fn windows_pen_info() {
        use super::windows::*;

        let info = PenInfo {
            pointer_flags: POINTER_FLAG_DOWN | POINTER_FLAG_INCONTACT,
            pen_flags: PEN_FLAG_BARREL,
            pen_mask: PEN_MASK_PRESSURE | PEN_MASK_TILT_X | PEN_MASK_TILT_Y | PEN_MASK_ROTATION,
            pressure: 512,
            rotation: 370,
            tilt_x: 30,
            tilt_y: -100,
        };
        assert_eq!(phase(info.pointer_flags), TabletToolPhase::Down);
        let data = data(&info);
        assert_eq!(data.force, Some(Force::Normalized(0.5)));
        assert_eq!(data.tilt, Some(TabletToolTilt { x: 30, y: -90 }));
        assert_eq!(data.twist, Some(10));
        assert!(data.buttons.contains(TabletToolButton::Contact));
        assert!(data.buttons.contains(TabletToolButton::Barrel));

        // A hovering pen with no pressure, rotation or tilt support.
        let info = PenInfo { pressure: 2000, ..Default::default() };
        assert_eq!(phase(info.pointer_flags), TabletToolPhase::Moved);
        let hover = super::windows::data(&info);
        assert_eq!(hover.force, None);
        assert_eq!(hover.tilt, None);
        assert_eq!(hover.twist, None);
        assert!(hover.buttons.is_empty());

        // Pressure is bounded, and a device with only one tilt axis reports the other as 0.
        let info = PenInfo {
            pen_mask: PEN_MASK_PRESSURE | PEN_MASK_TILT_X,
            pressure: 2000,
            tilt_x: -45,
            tilt_y: 60,
            ..Default::default()
        };
        let data = super::windows::data(&info);
        assert_eq!(data.force, Some(Force::Normalized(1.0)));
        assert_eq!(data.tilt, Some(TabletToolTilt { x: -45, y: 0 }));

        assert_eq!(phase(POINTER_FLAG_UP), TabletToolPhase::Up);
        assert_eq!(phase(POINTER_FLAG_UP | POINTER_FLAG_CANCELED), TabletToolPhase::Cancelled);
        assert_eq!(kind(0), TabletToolKind::Pen);
        assert_eq!(kind(PEN_FLAG_INVERTED), TabletToolKind::Eraser);
        assert_eq!(kind(PEN_FLAG_ERASER), TabletToolKind::Eraser);
        assert_eq!(kind(PEN_FLAG_BARREL), TabletToolKind::Pen);
    }

    #[test]
    fn x11_valuators() {
        use super::x11::*;

        let pressure_range = ValuatorRange { min: 0.0, max: 65535.0 };
        assert_eq!(pressure(0.0, pressure_range), Force::Normalized(0.0));
        assert_eq!(pressure(65535.0, pressure_range), Force::Normalized(1.0));
        assert_eq!(pressure(70000.0, pressure_range), Force::Normalized(1.0));
        let Force::Normalized(half) = pressure(32767.5, pressure_range) else { unreachable!() };
        assert!((half - 0.5).abs() < 1e-9);
        assert_eq!(pressure(10.0, ValuatorRange { min: 5.0, max: 5.0 }), Force::Normalized(0.0));

        // The Wacom driver's range, in degrees.
        let wacom = ValuatorRange { min: -64.0, max: 63.0 };
        assert_eq!(tilt(-64.0, wacom), -64);
        assert_eq!(tilt(20.0, wacom), 20);
        // The libinput driver's range, in degrees.
        let libinput = ValuatorRange { min: -64.0, max: 64.0 };
        assert_eq!(tilt(64.0, libinput), 64);
        // Any other range maps onto -90..90.
        let unsigned = ValuatorRange { min: 0.0, max: 127.0 };
        assert_eq!(tilt(0.0, unsigned), -90);
        assert_eq!(tilt(127.0, unsigned), 90);
        assert_eq!(tilt(63.5, unsigned), 0);
        assert_eq!(tilt(1.0, ValuatorRange { min: 0.0, max: 0.0 }), 0);

        assert_eq!(button(1), Some(TabletToolButton::Contact));
        assert_eq!(button(2), Some(TabletToolButton::Other(1)));
        assert_eq!(button(3), Some(TabletToolButton::Barrel));
        assert_eq!(button(4), None);
        assert_eq!(button(7), None);
        assert_eq!(button(8), Some(TabletToolButton::Other(3)));
        assert_eq!(button(12), Some(TabletToolButton::Other(12)));

        assert_eq!(kind("Wacom Intuos Pro M Pen stylus"), TabletToolKind::Pen);
        assert_eq!(kind("Wacom Intuos Pro M Pen eraser"), TabletToolKind::Eraser);
        assert_eq!(kind("Wacom One Pen Eraser (0x80d0c0f1)"), TabletToolKind::Eraser);
    }

    #[test]
    fn wayland_axes() {
        use super::wayland::*;

        assert_eq!(pressure(0), Force::Normalized(0.0));
        assert_eq!(pressure(65535), Force::Normalized(1.0));
        assert_eq!(tangential_force(-65535), -1.0);
        assert_eq!(tangential_force(65535 * 2), 1.0);
        assert_eq!(tangential_force(0), 0.0);

        assert_eq!(button(0x14b), TabletToolButton::Other(1));
        assert_eq!(button(0x14c), TabletToolButton::Barrel);
        assert_eq!(button(0x149), TabletToolButton::Other(5));
        assert_eq!(button(0x110), TabletToolButton::Other(0x110));
    }
}
