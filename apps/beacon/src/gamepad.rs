//! Controller passthrough: the phone's controller becomes a virtual Xbox 360 or DualShock 4
//! pad (Settings, Controller Type) through
//! ViGEmBus, plugged in while the phone reports a controller and unplugged when it goes.
//! Without ViGEmBus installed Beacon doesn't offer controller input at all.
//!
//! Phoros buttons (bit 0 up): A, B, X, Y, LB, RB, LS, RS, Up, Down, Left, Right, Menu,
//! Options, Home. Sticks are up-positive on both sides.

use beacon_host_core::phoros_wire::packet::ControllerReport;
use std::sync::Mutex;
use vigem_client::{Client, DS4Report, DualShock4Wired, TargetId, XButtons, XGamepad, Xbox360Wired};

enum Pad {
    Xbox(Xbox360Wired<Client>),
    DualShock(DualShock4Wired<Client>),
}

pub struct Gamepad {
    pad: Mutex<Option<Pad>>,
    last_sequence: Mutex<Option<u16>>,
}

/// True when ViGEmBus is installed and reachable.
pub fn available() -> bool {
    Client::connect().is_ok()
}

fn xbuttons(b: u32) -> u16 {
    const MAP: [(u32, u16); 15] = [
        (0, XButtons::A), (1, XButtons::B), (2, XButtons::X), (3, XButtons::Y),
        (4, XButtons::LB), (5, XButtons::RB), (6, XButtons::LTHUMB), (7, XButtons::RTHUMB),
        (8, XButtons::UP), (9, XButtons::DOWN), (10, XButtons::LEFT), (11, XButtons::RIGHT),
        (12, XButtons::START), (13, XButtons::BACK), (14, XButtons::GUIDE),
    ];
    MAP.iter().filter(|(bit, _)| b & (1 << bit) != 0).fold(0, |acc, (_, x)| acc | x)
}

/// Phoros report to a DualShock 4 HID report: the d-pad is a hat (0 up, clockwise, 8 none),
/// sticks are 0-255 with down positive.
fn ds4_report(r: &ControllerReport) -> DS4Report {
    let b = r.buttons;
    let on = |bit: u32| b & (1 << bit) != 0;
    let (up, down, left, right) = (on(8), on(9), on(10), on(11));
    let hat: u16 = match (up, right, down, left) {
        (true, true, _, _) => 1,
        (_, true, true, _) => 3,
        (_, _, true, true) => 5,
        (true, _, _, true) => 7,
        (true, _, _, _) => 0,
        (_, true, _, _) => 2,
        (_, _, true, _) => 4,
        (_, _, _, true) => 6,
        _ => 8,
    };
    const MAP: [(u32, u16); 8] = [(2, 1 << 4), (0, 1 << 5), (1, 1 << 6), (3, 1 << 7), (4, 1 << 8), (5, 1 << 9), (13, 1 << 12), (12, 1 << 13)];
    let mut buttons = hat | MAP.iter().filter(|(bit, _)| on(*bit)).fold(0, |acc, (_, m)| acc | m);
    if on(6) {
        buttons |= 1 << 14;
    }
    if on(7) {
        buttons |= 1 << 15;
    }
    if r.left_trigger > 0 {
        buttons |= 1 << 10;
    }
    if r.right_trigger > 0 {
        buttons |= 1 << 11;
    }
    let axis = |v: i16, flip: bool| -> u8 {
        let v = if flip { -(v as i32) } else { v as i32 };
        ((v + 32768) >> 8).clamp(0, 255) as u8
    };
    DS4Report {
        thumb_lx: axis(r.left_x, false),
        thumb_ly: axis(r.left_y, true),
        thumb_rx: axis(r.right_x, false),
        thumb_ry: axis(r.right_y, true),
        buttons,
        special: if on(14) { 1 } else { 0 },
        trigger_l: r.left_trigger,
        trigger_r: r.right_trigger,
    }
}

impl Gamepad {
    pub fn new() -> Self {
        Self { pad: Mutex::new(None), last_sequence: Mutex::new(None) }
    }

    /// Unplugs the virtual pad (passthrough turned off, or the type changed).
    pub fn unplug(&self) {
        if let Some(p) = self.pad.lock().unwrap().take() {
            match p {
                Pad::Xbox(mut t) => drop(t.unplug()),
                Pad::DualShock(mut t) => drop(t.unplug()),
            }
            log::info!("controller unplugged");
        }
    }

    pub fn report(&self, attached: bool, r: &ControllerReport) {
        // A report sent on both transports arrives twice: play the first copy only.
        if let Some(seq) = r.sequence {
            let mut last = self.last_sequence.lock().unwrap();
            if let Some(prev) = *last {
                if !ControllerReport::is_newer(seq, prev) {
                    return;
                }
            }
            *last = Some(seq);
        }
        let settings = crate::settings::get();
        if !attached || !settings.controller_enabled {
            self.unplug();
            return;
        }
        let mut pad = self.pad.lock().unwrap();
        let want_ds4 = settings.controller_type == "ds4";
        if matches!((&*pad, want_ds4), (Some(Pad::Xbox(_)), true) | (Some(Pad::DualShock(_)), false)) {
            drop(pad);
            self.unplug();
            pad = self.pad.lock().unwrap();
        }
        if pad.is_none() {
            let Ok(client) = Client::connect() else { return };
            let plugged = if want_ds4 {
                let mut t = DualShock4Wired::new(client, TargetId::DUALSHOCK4_WIRED);
                (t.plugin().is_ok() && t.wait_ready().is_ok()).then_some(Pad::DualShock(t))
            } else {
                let mut t = Xbox360Wired::new(client, TargetId::XBOX360_WIRED);
                (t.plugin().is_ok() && t.wait_ready().is_ok()).then_some(Pad::Xbox(t))
            };
            let Some(p) = plugged else {
                log::warn!("could not plug in the virtual controller");
                return;
            };
            log::info!("virtual {} controller plugged in", if want_ds4 { "DualShock 4" } else { "Xbox 360" });
            *pad = Some(p);
        }
        match pad.as_mut() {
            Some(Pad::Xbox(p)) => {
                let state = XGamepad {
                    buttons: XButtons { raw: xbuttons(r.buttons) },
                    left_trigger: r.left_trigger,
                    right_trigger: r.right_trigger,
                    thumb_lx: r.left_x,
                    thumb_ly: r.left_y,
                    thumb_rx: r.right_x,
                    thumb_ry: r.right_y,
                };
                let _ = p.update(&state);
            }
            Some(Pad::DualShock(p)) => {
                let _ = p.update(&ds4_report(r));
            }
            None => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn buttons_map_to_xinput_bits() {
        assert_eq!(xbuttons(0b1), XButtons::A);
        assert_eq!(xbuttons(1 << 12 | 1 << 13), XButtons::START | XButtons::BACK);
        assert_eq!(xbuttons(1 << 8 | 1 << 11), XButtons::UP | XButtons::RIGHT);
        assert_eq!(xbuttons(1 << 14), XButtons::GUIDE);
    }
}
