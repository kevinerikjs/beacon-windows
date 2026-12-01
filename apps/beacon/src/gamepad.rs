//! Controller passthrough: the phone's controller becomes a virtual Xbox 360 pad through
//! ViGEmBus, plugged in while the phone reports a controller and unplugged when it goes.
//! Without ViGEmBus installed Beacon doesn't offer controller input at all.
//!
//! Phoros buttons (bit 0 up): A, B, X, Y, LB, RB, LS, RS, Up, Down, Left, Right, Menu,
//! Options, Home. Sticks are up-positive on both sides.

use beacon_host_core::phoros_wire::packet::ControllerReport;
use std::sync::Mutex;
use vigem_client::{Client, TargetId, XButtons, XGamepad, Xbox360Wired};

pub struct Gamepad {
    pad: Mutex<Option<Xbox360Wired<Client>>>,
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

impl Gamepad {
    pub fn new() -> Self {
        Self { pad: Mutex::new(None), last_sequence: Mutex::new(None) }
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
        let mut pad = self.pad.lock().unwrap();
        if !attached {
            if let Some(mut p) = pad.take() {
                let _ = p.unplug();
                log::info!("controller unplugged");
            }
            return;
        }
        if pad.is_none() {
            let Ok(client) = Client::connect() else { return };
            let mut target = Xbox360Wired::new(client, TargetId::XBOX360_WIRED);
            if target.plugin().is_err() || target.wait_ready().is_err() {
                log::warn!("could not plug in the virtual Xbox controller");
                return;
            }
            log::info!("virtual Xbox controller plugged in");
            *pad = Some(target);
        }
        if let Some(p) = pad.as_mut() {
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
