//! The phone's button bar, the same Default layout Beacon for Mac starts with: click modes,
//! media keys, seek, and the live keyboard. Click modes and the keyboard run on the phone;
//! tap buttons come back as `media_key` with their `controlID`.

use beacon_host_core::phoros_wire::message::ControlButton;
use windows::Win32::UI::Input::KeyboardAndMouse::{VIRTUAL_KEY, VK_LEFT, VK_MEDIA_NEXT_TRACK, VK_MEDIA_PLAY_PAUSE, VK_MEDIA_PREV_TRACK, VK_RIGHT};

fn button(id: &str, symbol: &str, label: &str, mode: &str, prominent: bool) -> ControlButton {
    ControlButton {
        id: id.into(),
        symbol: symbol.into(),
        label: label.into(),
        prominent: prominent.then_some(true),
        mode: Some(mode.into()),
        ..Default::default()
    }
}

pub fn default_layout() -> Vec<ControlButton> {
    vec![
        button("win.left_click", "cursorarrow.click", "Left Click", "click_left", false),
        button("win.seek_back", "arrow.counterclockwise", "Seek Back", "tap", false),
        button("win.previous", "backward.fill", "Previous", "tap", false),
        button("win.play_pause", "playpause.fill", "Play/Pause", "tap", true),
        button("win.next", "forward.fill", "Next", "tap", false),
        button("win.seek_forward", "arrow.clockwise", "Seek Forward", "tap", false),
        button("win.keyboard", "keyboard", "Keyboard", "keyboard", false),
        button("win.right_click", "cursorarrow.click.2", "Right Click", "click_right", false),
    ]
}

/// The key a tap button presses; None for buttons the phone handles itself.
pub fn key_for(control_id: &str) -> Option<VIRTUAL_KEY> {
    Some(match control_id {
        "win.seek_back" => VK_LEFT,
        "win.previous" => VK_MEDIA_PREV_TRACK,
        "win.play_pause" => VK_MEDIA_PLAY_PAUSE,
        "win.next" => VK_MEDIA_NEXT_TRACK,
        "win.seek_forward" => VK_RIGHT,
        _ => return None,
    })
}
