//! Read v2 placement keys on a topology change only. Never migrate or discard
//! a saved profile merely because Windows cannot resolve a target right now.
use super::*;
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use windows::Win32::{Devices::Display::*, Graphics::Gdi::MONITORINFOEXW};
use zgs_core::{paths::sha256_hex, settings::AppSettings};

fn string(buf: &[u16]) -> String {
    String::from_utf16_lossy(&buf[..buf.iter().position(|&n| n == 0).unwrap_or(buf.len())]).trim().to_uppercase()
}

fn physical_paths() -> Option<BTreeMap<String, BTreeSet<String>>> {
    let mut result = BTreeMap::<String, BTreeSet<String>>::new();
    let (mut n, mut m) = (0, 0);
    unsafe {
        GetDisplayConfigBufferSizes(QDC_ONLY_ACTIVE_PATHS, &mut n, &mut m).ok().ok()?;
        let mut paths = vec![DISPLAYCONFIG_PATH_INFO::default(); n as usize];
        let mut modes = vec![DISPLAYCONFIG_MODE_INFO::default(); m as usize];
        QueryDisplayConfig(QDC_ONLY_ACTIVE_PATHS, &mut n, paths.as_mut_ptr(), &mut m, modes.as_mut_ptr(), None)
            .ok()
            .ok()?;
        for p in paths.iter().take(n as usize) {
            let mut src = DISPLAYCONFIG_SOURCE_DEVICE_NAME::default();
            src.header = DISPLAYCONFIG_DEVICE_INFO_HEADER {
                r#type: DISPLAYCONFIG_DEVICE_INFO_GET_SOURCE_NAME,
                size: size_of_val(&src) as _,
                adapterId: p.sourceInfo.adapterId,
                id: p.sourceInfo.id,
            };
            let mut dst = DISPLAYCONFIG_TARGET_DEVICE_NAME::default();
            dst.header = DISPLAYCONFIG_DEVICE_INFO_HEADER {
                r#type: DISPLAYCONFIG_DEVICE_INFO_GET_TARGET_NAME,
                size: size_of_val(&dst) as _,
                adapterId: p.targetInfo.adapterId,
                id: p.targetInfo.id,
            };
            if DisplayConfigGetDeviceInfo(&mut src.header) != 0 || DisplayConfigGetDeviceInfo(&mut dst.header) != 0
            {
                return None;
            }
            let (gdi, name) = (string(&src.viewGdiDeviceName), string(&dst.monitorDevicePath));
            if gdi.is_empty() || name.is_empty() {
                return None;
            }
            result.entry(gdi).or_default().insert(name);
        }
    }
    Some(result)
}

#[derive(Clone)]
struct Screen {
    gdi: String,
    bounds: RECT,
    work: RECT,
    primary: bool,
}

unsafe extern "system" fn screen(h: HMONITOR, _: HDC, _: *mut RECT, data: LPARAM) -> windows::core::BOOL {
    let mut mi = MONITORINFOEXW::default();
    mi.monitorInfo.cbSize = size_of_val(&mi) as u32;
    if unsafe { GetMonitorInfoW(h, &mut mi.monitorInfo) }.as_bool() {
        let screens = unsafe { &mut *(data.0 as *mut Vec<Screen>) };
        screens.push(Screen {
            gdi: string(&mi.szDevice),
            bounds: mi.monitorInfo.rcMonitor,
            work: mi.monitorInfo.rcWork,
            primary: mi.monitorInfo.dwFlags & 1 != 0,
        });
    }
    true.into()
}

pub fn restore(s: &mut AppSettings, remote: bool, w: i32, h: i32) {
    if !s
        .extra
        .get("placementProfiles")
        .and_then(Value::as_object)
        .is_some_and(|m| m.keys().any(|k| k.starts_with("topology-v1:")))
    {
        return;
    }
    let mut screens = Vec::<Screen>::new();
    unsafe {
        let _ = EnumDisplayMonitors(None, None, Some(screen), LPARAM((&raw mut screens) as isize));
    }
    if screens.is_empty() {
        return;
    }
    let class = if remote { "rdp" } else { "console" };
    if let Some(paths) = physical_paths().filter(|m| screens.iter().all(|s| m.contains_key(&s.gdi))) {
        if resolve(s, class, &screens, w, h, |d| {
            format!("path:{}", paths[d].iter().cloned().collect::<Vec<_>>().join("\0"))
        }) {
            return;
        }
    }
    resolve(s, class, &screens, w, h, |d| format!("gdi:{class}|{d}"));
}

fn resolve(
    s: &mut AppSettings,
    class: &str,
    screens: &[Screen],
    w: i32,
    h: i32,
    identity: impl Fn(&str) -> String,
) -> bool {
    let monitors: BTreeMap<_, _> = screens
        .iter()
        .map(|d| {
            let id = format!("{class}|{}", identity(&d.gdi));
            (format!("monitor-v1:{}", sha256_hex(id.as_bytes())), d)
        })
        .collect();
    let keys = monitors.keys().cloned().collect::<Vec<_>>().join("|");
    let canonical = format!("v1|{class}|views={}|{keys}", screens.len());
    let key = format!("topology-v1:{}", sha256_hex(canonical.as_bytes()));
    let Some(profile) =
        s.extra.get("placementProfiles").and_then(|p| p.get(&key)).cloned().filter(Value::is_object)
    else {
        return false;
    };
    let docked = profile["isDocked"].as_bool().unwrap_or(true);
    let preferred = profile[if docked { "dockedMonitorKey" } else { "floatingMonitorKey" }].as_str();
    let Some((id, monitor)) =
        preferred.and_then(|k| monitors.get_key_value(k)).or_else(|| monitors.iter().find(|(_, m)| m.primary))
    else {
        return false;
    };
    let position = |start: i32, end: i32, extent: i32, ratio: f64| {
        start + ((end - start - extent).max(0) as f64 * ratio.clamp(0., 1.)).round() as i32
    };
    s.taskbar_docked = docked;
    if docked {
        let r = monitor.bounds;
        let ratio = profile["taskbarPositions"][id.as_str()].as_f64().unwrap_or(1.);
        s.extra.insert("dockTaskbarMonitor".into(), json!(make_monitor_key(r)));
        s.extra.insert("dockTaskbarX".into(), json!(position(r.left, r.right, w, ratio)));
    } else {
        let r = monitor.work;
        s.window_x = Some(position(r.left, r.right, w, profile["floatingX"].as_f64().unwrap_or(0.5)));
        s.window_y = Some(position(r.top, r.bottom, h, profile["floatingY"].as_f64().unwrap_or(0.)));
    }
    true
}

#[test]
fn negative_monitor_and_remote_profiles_are_separate() {
    let mut settings = AppSettings::default();
    let work = RECT { left: -1920, top: -100, right: 0, bottom: 900 };
    let screens = [Screen { gdi: "X".into(), bounds: work, work, primary: true }];
    let id = format!("monitor-v1:{}", sha256_hex(b"rdp|gdi:rdp|X"));
    let key = format!("topology-v1:{}", sha256_hex(format!("v1|rdp|views=1|{id}").as_bytes()));
    settings
        .extra
        .insert("placementProfiles".into(), json!({key:{"isDocked":false,"floatingX":0.5,"floatingY":0.25}}));
    let initial = settings.extra.clone();
    assert!(!resolve(&mut settings, "console", &screens, 320, 40, |_| "gdi:console|X".into()));
    assert!(resolve(&mut settings, "rdp", &screens, 320, 40, |_| "gdi:rdp|X".into()));
    assert_eq!((settings.window_x, settings.window_y), (Some(-1120), Some(140)));
    assert_eq!(settings.extra, initial);
}
