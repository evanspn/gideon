//! Touch-gesture classification and Bluetooth-remote key mapping, shared by
//! every input backend.
//!
//! The Kobo evdev reader ([`crate::kobo_input`], Linux only) and the desktop
//! window backend ([`crate::desktop`]) both turn raw contacts into
//! [`UiEvent`]s through these same functions, so a mouse drag on the desktop
//! is classified exactly like a finger on the panel: same tap slop, same
//! long-press time, same drag coalescing, same remote key table.

use crate::input::UiEvent;

// --- Bluetooth page-turn remote keys (standard HID, linux/input-event-codes.h)
//
// Cheap BT "page turner" / camera-shutter remotes present as an HID keyboard or
// consumer-control device and send one of a handful of common keys. There's no
// single standard, so we accept the whole family and map each to a page turn,
// splitting them into an intuitive "forward" (down/right/louder/next) and
// "back" (up/left/quieter/previous). In the reader these turn the page; in a
// list they page it — the same as the Libra's physical buttons.
pub const KEY_ENTER: u16 = 28;
pub const KEY_SPACE: u16 = 57;
pub const KEY_UP: u16 = 103;
pub const KEY_PAGEUP: u16 = 104;
pub const KEY_LEFT: u16 = 105;
pub const KEY_RIGHT: u16 = 106;
pub const KEY_DOWN: u16 = 108;
pub const KEY_PAGEDOWN: u16 = 109;
pub const KEY_VOLUMEDOWN: u16 = 114;
pub const KEY_VOLUMEUP: u16 = 115;
pub const KEY_NEXTSONG: u16 = 163;
pub const KEY_PREVIOUSSONG: u16 = 165;

/// Map a Bluetooth-remote key code to the page turn it should trigger, or
/// `None` if it isn't one of the keys these remotes send. Forward =
/// down / right / page-down / volume-up / next; back = the opposites.
///
/// These are [`UiEvent::RemoteNext`]/[`UiEvent::RemotePrev`], NOT the bezel
/// buttons' `PageForward`/`PageBack`: a remote doesn't rotate with the device,
/// so its direction must stay fixed no matter how the Kobo is held.
pub fn remote_key_to_page(code: u16) -> Option<UiEvent> {
    match code {
        KEY_VOLUMEUP | KEY_PAGEDOWN | KEY_RIGHT | KEY_DOWN | KEY_SPACE | KEY_ENTER
        | KEY_NEXTSONG => Some(UiEvent::RemoteNext),
        KEY_VOLUMEDOWN | KEY_PAGEUP | KEY_LEFT | KEY_UP | KEY_PREVIOUSSONG => {
            Some(UiEvent::RemotePrev)
        }
        _ => None,
    }
}

/// Drags shorter than this (in screen pixels, either axis) are taps.
pub const TAP_SLOP_PX: u32 = 30;

/// Contacts held at least this long without travel are long-presses.
pub const LONG_PRESS_MS: u64 = 600;

/// Turn a completed gesture (screen coordinates + hold time) into a
/// [`UiEvent`].
pub(crate) fn classify_gesture(start: (u32, u32), end: (u32, u32), held_ms: u64) -> UiEvent {
    if start.0.abs_diff(end.0) <= TAP_SLOP_PX && start.1.abs_diff(end.1) <= TAP_SLOP_PX {
        if held_ms >= LONG_PRESS_MS {
            UiEvent::LongPress { x: end.0, y: end.1 }
        } else {
            UiEvent::Tap { x: end.0, y: end.1 }
        }
    } else {
        UiEvent::Swipe {
            x0: start.0,
            y0: start.1,
            x1: end.0,
            y1: end.1,
        }
    }
}

/// The in-flight counterpart of [`classify_gesture`]: a contact that has
/// already travelled past the tap slop is a drag in progress. Under the slop
/// it is still a candidate tap, and reporting it early would make a control
/// move under a finger that is about to tap something else.
pub(crate) fn classify_motion(start: (u32, u32), at: (u32, u32)) -> Option<UiEvent> {
    if start.0.abs_diff(at.0) <= TAP_SLOP_PX && start.1.abs_diff(at.1) <= TAP_SLOP_PX {
        return None;
    }
    Some(UiEvent::Drag {
        x0: start.0,
        y0: start.1,
        x1: at.0,
        y1: at.1,
    })
}

/// A contact held for the long-press time is a hold only if it has not left
/// the tap slop; one already on the move is a drag, and stays one.
pub(crate) fn classify_hold(start: (u32, u32), at: (u32, u32)) -> Option<UiEvent> {
    if start.0.abs_diff(at.0) <= TAP_SLOP_PX && start.1.abs_diff(at.1) <= TAP_SLOP_PX {
        Some(UiEvent::Hold { x: at.0, y: at.1 })
    } else {
        None
    }
}

/// Queue an event, collapsing a run of in-flight drags into the newest one.
///
/// The panel reports motion far faster than an e-ink repaint completes. If
/// each report were queued, a scrub would leave the UI painting positions the
/// finger left behind seconds ago. Coalescing means a slow repaint costs
/// resolution, never sync.
pub(crate) fn queue(pending: &mut std::collections::VecDeque<UiEvent>, event: UiEvent) {
    if matches!(event, UiEvent::Drag { .. }) && matches!(pending.back(), Some(UiEvent::Drag { .. }))
    {
        pending.pop_back();
    }
    pending.push_back(event);
}
