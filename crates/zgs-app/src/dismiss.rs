//! Non-activating previews cannot rely on WM_ACTIVATE. Listen for button
//! presses only while the preview is visible. Never capture, suppress or replay
//! another window's input. Movement and button-up packets are ignored.
//! When Windows routes wheel events only to the foreground window, the visible
//! preview accepts the local wheel delta only if the cursor hits the preview.
use windows::Win32::Foundation::{HWND, LPARAM, POINT};
use windows::Win32::UI::Input::{
    GetRawInputData, GetRegisteredRawInputDevices, HRAWINPUT, RAWINPUT, RAWINPUTDEVICE, RAWINPUTHEADER,
    RID_INPUT, RIDEV_INPUTSINK, RIDEV_REMOVE, RIM_TYPEMOUSE, RegisterRawInputDevices,
};
use windows::Win32::UI::WindowsAndMessaging::{
    GetMessagePos, RI_MOUSE_LEFT_BUTTON_DOWN, RI_MOUSE_MIDDLE_BUTTON_DOWN, RI_MOUSE_RIGHT_BUTTON_DOWN,
};
use zgs_core::ipc::UiBounds;

const DEVICE_SIZE: u32 = size_of::<RAWINPUTDEVICE>() as u32;

pub struct PressListener(HWND);

fn mouse_owner() -> Result<Option<HWND>, ()> {
    let mut count = 0u32;
    let first = unsafe { GetRegisteredRawInputDevices(None, &mut count, DEVICE_SIZE) };
    if first == u32::MAX && count == 0 {
        return Err(());
    }
    if count == 0 {
        return Ok(None);
    }
    let mut devices = vec![RAWINPUTDEVICE::default(); count as usize];
    let read = unsafe {
        GetRegisteredRawInputDevices(Some(devices.as_mut_ptr()), &mut count, DEVICE_SIZE)
    };
    if read == u32::MAX {
        return Err(());
    }
    let devices = devices.get(..read as usize).ok_or(())?;
    Ok(devices.iter().find(|d| d.usUsagePage == 1 && d.usUsage == 2).map(|d| d.hwndTarget))
}

impl PressListener {
    pub fn attach(hwnd: HWND) -> Option<Self> {
        if mouse_owner() != Ok(None) {
            return None;
        }
        let mouse = RAWINPUTDEVICE { usUsagePage: 1, usUsage: 2, dwFlags: RIDEV_INPUTSINK, hwndTarget: hwnd };
        unsafe { RegisterRawInputDevices(&[mouse], DEVICE_SIZE) }.ok()?;
        Some(Self(hwnd))
    }
}

impl Drop for PressListener {
    fn drop(&mut self) {
        // Always remove our registration unless another HWND actively replaced ownership.
        if !matches!(mouse_owner(), Ok(Some(owner)) if owner != self.0) {
            let mouse = RAWINPUTDEVICE {
                usUsagePage: 1,
                usUsage: 2,
                dwFlags: RIDEV_REMOVE,
                hwndTarget: HWND::default(),
            };
            let _ = unsafe { RegisterRawInputDevices(&[mouse], DEVICE_SIZE) };
        }
    }
}

fn is_press(flags: u32) -> bool {
    flags & (RI_MOUSE_LEFT_BUTTON_DOWN | RI_MOUSE_MIDDLE_BUTTON_DOWN | RI_MOUSE_RIGHT_BUTTON_DOWN) != 0
}

pub enum PreviewInput {
    Press(POINT),
    Wheel(POINT, i16),
}
pub fn preview_input(param: LPARAM) -> Option<PreviewInput> {
    use windows::Win32::UI::WindowsAndMessaging::{
        MOUSEWHEEL_ROUTING_FOCUS, RI_MOUSE_WHEEL, SPI_GETMOUSEWHEELROUTING, SystemParametersInfoW,
    };
    let mut input = RAWINPUT::default();
    let mut len = size_of::<RAWINPUT>() as u32;
    unsafe {
        let read = GetRawInputData(
            HRAWINPUT(param.0 as *mut _),
            RID_INPUT,
            Some((&raw mut input).cast()),
            &mut len,
            size_of::<RAWINPUTHEADER>() as u32,
        );
        if read == u32::MAX || input.header.dwType != RIM_TYPEMOUSE.0 {
            return None;
        }
        let buttons = input.data.mouse.Anonymous.Anonymous;
        let flags = buttons.usButtonFlags as u32;
        if !is_press(flags) && flags & RI_MOUSE_WHEEL == 0 {
            return None;
        }
        let pos = GetMessagePos();
        let point = POINT { x: pos as i16 as i32, y: (pos >> 16) as i16 as i32 };
        if is_press(flags) {
            return Some(PreviewInput::Press(point));
        }
        let mut routing = 0u32;
        SystemParametersInfoW(SPI_GETMOUSEWHEELROUTING, 0, Some((&raw mut routing).cast()), Default::default())
            .ok()?;
        (routing == MOUSEWHEEL_ROUTING_FOCUS).then_some(PreviewInput::Wheel(point, buttons.usButtonData as i16))
    }
}

pub fn outside(p: POINT, popup: UiBounds, anchor: UiBounds) -> bool {
    let inside = |r: UiBounds| (r.x..r.x + r.width).contains(&p.x) && (r.y..r.y + r.height).contains(&p.y);
    !inside(popup) && !inside(anchor)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn presses_close_outside_but_allow_card_and_dock_switching() {
        let popup = UiBounds { x: -1100, y: 80, width: 960, height: 642 };
        let anchor = UiBounds { x: -820, y: 734, width: 400, height: 60 };
        for (x, y, close) in [
            (-1100, 80, false),
            (-141, 721, false),
            (-140, 721, true),
            (-650, 731, true),
            (-600, 765, false),
            (-1600, 40, true),
            (0, 0, true),
        ] {
            assert_eq!(outside(POINT { x, y }, popup, anchor), close);
        }
        for f in [1, 4, 16] {
            assert!(is_press(f));
        }
        for f in [0, 2, 8, 32, 1024, 2048] {
            assert!(!is_press(f));
        }
    }
}
