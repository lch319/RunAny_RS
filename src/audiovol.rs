//! 音量与亮度。
//!
//! * 音量：WASAPI（`IAudioEndpointVolume` 管系统总音量，`ISimpleAudioVolume`
//!   管某个进程的会话音量）。不用媒体键 —— 媒体键一次固定 2%，既不能设绝对值，
//!   也没法只改某个程序。
//! * 亮度：DDC/CI（`SetVCPFeature` + VCP `0x10`）。台式机外接显示器只有这一条路，
//!   笔记本的 WMI 那条仍留在 `actions` 里当兜底。

#![cfg(windows)]

use std::cell::RefCell;
use std::collections::HashMap;
use std::sync::{mpsc, Mutex, OnceLock};

use windows::core::Interface;
use windows::Win32::Devices::Display::{
    DestroyPhysicalMonitors, GetNumberOfPhysicalMonitorsFromHMONITOR,
    GetPhysicalMonitorsFromHMONITOR, GetVCPFeatureAndVCPFeatureReply, PHYSICAL_MONITOR,
    SetVCPFeature,
};
use windows::Win32::Foundation::{LPARAM, RECT, TRUE};
use windows::Win32::Graphics::Gdi::{
    EnumDisplayMonitors, GetMonitorInfoW, HDC, HMONITOR, MONITORINFOEXW,
};
use windows::Win32::Media::Audio::Endpoints::IAudioEndpointVolume;
use windows::Win32::Media::Audio::{
    eConsole, eRender, IAudioSessionControl2, IAudioSessionManager2, IMMDeviceEnumerator,
    ISimpleAudioVolume, MMDeviceEnumerator,
};
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CLSCTX_ALL, COINIT_APARTMENTTHREADED,
};

/// 每个线程调一次就够（重复调返回 S_FALSE 也无所谓）。
fn init_com() {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
    }
}

// ---------------------------------------------------------------------------
// 音量
// ---------------------------------------------------------------------------

thread_local! {
    /// 默认播放设备的音量接口缓存。
    ///
    /// 每次都 `CoCreateInstance` + `GetDefaultAudioEndpoint` + `Activate`
    /// 要几十甚至上百毫秒；长按连发时主线程每隔几十毫秒就卡一次，连发也就
    /// 成了「一格格慢慢爬」。对象本身可以在同一线程复用；设备切换等失效情况
    /// 由 `with_endpoint` 丢缓存重试兜底。
    static ENDPOINT: RefCell<Option<IAudioEndpointVolume>> = const { RefCell::new(None) };
    /// 进程会话音量接口缓存（按 pid）。
    static APP_SESSIONS: RefCell<HashMap<u32, ISimpleAudioVolume>> =
        RefCell::new(HashMap::new());
}

fn endpoint_create() -> Option<IAudioEndpointVolume> {
    init_com();
    unsafe {
        let enumerator: IMMDeviceEnumerator =
            CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL).ok()?;
        let device = enumerator.GetDefaultAudioEndpoint(eRender, eConsole).ok()?;
        device.Activate::<IAudioEndpointVolume>(CLSCTX_ALL, None).ok()
    }
}

fn endpoint() -> Option<IAudioEndpointVolume> {
    ENDPOINT.with(|slot| {
        if let Some(cached) = slot.borrow().as_ref() {
            return Some(cached.clone());
        }
        let created = endpoint_create()?;
        *slot.borrow_mut() = Some(created.clone());
        Some(created)
    })
}

/// 用缓存的接口调一次；失败（换了默认设备等）就丢掉缓存重建，再试一次。
fn with_endpoint<T>(
    f: impl Fn(&IAudioEndpointVolume) -> windows::core::Result<T>,
) -> Option<T> {
    let first = endpoint()?;
    match f(&first) {
        Ok(value) => Some(value),
        Err(_) => {
            ENDPOINT.with(|slot| *slot.borrow_mut() = None);
            drop(first);
            let again = endpoint()?;
            f(&again).ok()
        }
    }
}

/// 系统音量，0.0 ~ 1.0。
pub fn volume() -> Option<f32> {
    with_endpoint(|volume| unsafe { volume.GetMasterVolumeLevelScalar() })
}

pub fn set_volume(value: f32) {
    let value = value.clamp(0.0, 1.0);
    let _ = with_endpoint(|volume| unsafe {
        volume.SetMasterVolumeLevelScalar(value, std::ptr::null())
    });
}

pub fn muted() -> Option<bool> {
    with_endpoint(|volume| unsafe {
        volume.GetMute().map(|value| value.as_bool())
    })
}

pub fn set_mute(on: bool) {
    let _ = with_endpoint(|volume| unsafe { volume.SetMute(on, std::ptr::null()) });
}

/// 某个进程（0 = 系统总音量）的会话音量。
fn app_volume_create(pid: u32) -> Option<ISimpleAudioVolume> {
    init_com();
    unsafe {
        let enumerator: IMMDeviceEnumerator =
            CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL).ok()?;
        let device = enumerator.GetDefaultAudioEndpoint(eRender, eConsole).ok()?;
        let manager: IAudioSessionManager2 = device.Activate(CLSCTX_ALL, None).ok()?;
        let sessions = manager.GetSessionEnumerator().ok()?;
        let count = sessions.GetCount().ok()?;
        for index in 0..count {
            let Ok(control) = sessions.GetSession(index) else {
                continue;
            };
            let Ok(control2) = control.cast::<IAudioSessionControl2>() else {
                continue;
            };
            let Ok(session_pid) = control2.GetProcessId() else {
                continue;
            };
            if session_pid == pid {
                if let Ok(simple) = control.cast::<ISimpleAudioVolume>() {
                    return Some(simple);
                }
            }
        }
        None
    }
}

fn app_volume(pid: u32) -> Option<ISimpleAudioVolume> {
    APP_SESSIONS.with(|slot| {
        if let Some(cached) = slot.borrow().get(&pid) {
            return Some(cached.clone());
        }
        let created = app_volume_create(pid)?;
        let mut map = slot.borrow_mut();
        if map.len() >= 8 {
            map.clear();
        }
        map.insert(pid, created.clone());
        Some(created)
    })
}

fn forget_app_volume(pid: u32) {
    APP_SESSIONS.with(|slot| {
        slot.borrow_mut().remove(&pid);
    });
}

/// 应用音量读到 / 写到哪里；`pid == 0` 表示系统总音量。
pub fn read_volume(pid: u32) -> Option<f32> {
    if pid == 0 {
        return volume();
    }
    let simple = app_volume(pid)?;
    match unsafe { simple.GetMasterVolume() } {
        Ok(value) => Some(value),
        Err(_) => {
            forget_app_volume(pid);
            let again = app_volume(pid)?;
            unsafe { again.GetMasterVolume().ok() }
        }
    }
}

pub fn write_volume(pid: u32, value: f32) {
    let value = value.clamp(0.0, 1.0);
    if pid == 0 {
        set_volume(value);
        return;
    }
    if let Some(simple) = app_volume(pid) {
        unsafe {
            if simple.SetMasterVolume(value, std::ptr::null()).is_err() {
                forget_app_volume(pid);
                if let Some(again) = app_volume(pid) {
                    let _ = again.SetMasterVolume(value, std::ptr::null());
                }
            }
        }
    }
}

pub fn read_mute(pid: u32) -> Option<bool> {
    if pid == 0 {
        return muted();
    }
    let simple = app_volume(pid)?;
    match unsafe { simple.GetMute() } {
        Ok(value) => Some(value.as_bool()),
        Err(_) => {
            forget_app_volume(pid);
            let again = app_volume(pid)?;
            unsafe { again.GetMute().ok().map(|value| value.as_bool()) }
        }
    }
}

pub fn write_mute(pid: u32, on: bool) {
    if pid == 0 {
        set_mute(on);
        return;
    }
    if let Some(simple) = app_volume(pid) {
        unsafe {
            if simple.SetMute(on, std::ptr::null()).is_err() {
                forget_app_volume(pid);
                if let Some(again) = app_volume(pid) {
                    let _ = again.SetMute(on, std::ptr::null());
                }
            }
        }
    }
}

/// 解析一句「怎么调音量」：`+2` / `-2` / `30` / `50%` / `mute` / `unmute`。
#[derive(Debug, PartialEq)]
pub enum VolumeStep {
    /// 在当前值上加减（百分比）
    Delta(i32),
    /// 直接设成某个百分比
    Absolute(u8),
    Mute,
    Unmute,
    /// 静音 ↔ 取消静音（看当前状态翻）
    ToggleMute,
}

pub fn parse_volume_step(text: &str) -> Option<VolumeStep> {
    let text = text.trim();
    if text.is_empty() {
        return None;
    }
    let lower = text.to_ascii_lowercase();
    match lower.as_str() {
        "mute" | "静音" => return Some(VolumeStep::Mute),
        "unmute" | "取消静音" | "非静音" => return Some(VolumeStep::Unmute),
        "toggle" | "静音切换" | "切换静音" => return Some(VolumeStep::ToggleMute),
        _ => {}
    }
    let cleaned = lower.trim_end_matches('%').trim();
    let sign = cleaned.starts_with('+') || cleaned.starts_with('-');
    let number: f32 = cleaned.parse().ok()?;
    if sign {
        Some(VolumeStep::Delta(number.round() as i32))
    } else {
        Some(VolumeStep::Absolute(number.round().clamp(0.0, 100.0) as u8))
    }
}

/// 执行一句调节；返回执行后（或执行时）的音量百分比，方便界面回显。
pub fn apply_volume(pid: u32, step: &VolumeStep) -> Option<f32> {
    match step {
        VolumeStep::Mute => {
            write_mute(pid, true);
            read_volume(pid)
        }
        VolumeStep::Unmute => {
            write_mute(pid, false);
            read_volume(pid)
        }
        VolumeStep::ToggleMute => {
            let now = read_mute(pid).unwrap_or(false);
            write_mute(pid, !now);
            read_volume(pid)
        }
        VolumeStep::Absolute(percent) => {
            write_volume(pid, *percent as f32 / 100.0);
            // 设了音量还是静音状态时用户会以为没生效，顺手取消静音
            if read_mute(pid) == Some(true) {
                write_mute(pid, false);
            }
            read_volume(pid)
        }
        VolumeStep::Delta(delta) => {
            let current = read_volume(pid).unwrap_or(0.0);
            let next = (current * 100.0 + *delta as f32).clamp(0.0, 100.0);
            write_volume(pid, next / 100.0);
            if read_mute(pid) == Some(true) && *delta > 0 {
                write_mute(pid, false);
            }
            read_volume(pid)
        }
    }
}

/// 调一次音量并顺手返回**执行后的音量与静音状态**（OSD 要显示）。
///
/// 系统总音量走同一个 endpoint 一次读完再写（以前「读当前 → 写音量 → 读静音」
/// 各开一次 COM endpoint，长按连发时每秒几十次，纯开销）。
pub fn apply_volume_state(pid: u32, step: &VolumeStep) -> Option<(f32, bool)> {
    if pid == 0 {
        return with_endpoint(|volume| unsafe {
            let current = volume.GetMasterVolumeLevelScalar()?.clamp(0.0, 1.0);
            let muted = volume.GetMute()?.as_bool();
            let mut next = current;
            let mut next_muted = muted;
            match step {
                VolumeStep::Mute => next_muted = true,
                VolumeStep::Unmute => next_muted = false,
                VolumeStep::ToggleMute => next_muted = !muted,
                VolumeStep::Absolute(percent) => {
                    next = (*percent as f32 / 100.0).clamp(0.0, 1.0);
                    if next_muted {
                        next_muted = false;
                    }
                }
                VolumeStep::Delta(delta) => {
                    next = ((current * 100.0 + *delta as f32).clamp(0.0, 100.0) / 100.0)
                        .clamp(0.0, 1.0);
                    if next_muted && *delta > 0 {
                        next_muted = false;
                    }
                }
            }
            if (next - current).abs() > 0.0001 {
                volume.SetMasterVolumeLevelScalar(next, std::ptr::null())?;
            }
            if next_muted != muted {
                volume.SetMute(next_muted, std::ptr::null())?;
            }
            Ok((next, next_muted))
        });
    }
    let value = apply_volume(pid, step)?;
    Some((value, read_mute(pid).unwrap_or(false)))
}

// ---------------------------------------------------------------------------
// 亮度（DDC/CI）
// ---------------------------------------------------------------------------

/// 一台显示器 + 它的物理句柄（用完要 `DestroyPhysicalMonitors`）。
pub struct Monitor {
    pub handle: HMONITOR,
    pub name: String,
    pub primary: bool,
    pub rect: (i32, i32, i32, i32),
}

pub fn monitors() -> Vec<Monitor> {
    unsafe extern "system" fn callback(
        monitor: HMONITOR,
        _hdc: HDC,
        _rect: *mut RECT,
        data: LPARAM,
    ) -> windows::core::BOOL {
        let list = &mut *(data.0 as *mut Vec<Monitor>);
        let mut info = MONITORINFOEXW::default();
        info.monitorInfo.cbSize = std::mem::size_of::<MONITORINFOEXW>() as u32;
        // GetMonitorInfoW 只认 cbSize：MONITORINFOEXW 的前半段和 MONITORINFO 一样，
        // 传 ex 的指针照样能拿到 szDevice
        let mut name = String::new();
        let mut primary = false;
        let mut rect = (0, 0, 0, 0);
        if GetMonitorInfoW(monitor, &mut info as *mut _ as *mut _).as_bool() {
            primary = info.monitorInfo.dwFlags & 1 != 0;
            rect = (
                info.monitorInfo.rcMonitor.left,
                info.monitorInfo.rcMonitor.top,
                info.monitorInfo.rcMonitor.right,
                info.monitorInfo.rcMonitor.bottom,
            );
            // 设备名形如 `\\.\DISPLAY1`：换成「宽×高 · 主屏」这种能看懂的
            let device: Vec<u16> = info
                .szDevice
                .iter()
                .take_while(|code| **code != 0)
                .copied()
                .collect();
            name = String::from_utf16_lossy(&device);
        }
        list.push(Monitor {
            handle: monitor,
            name,
            primary,
            rect,
        });
        TRUE
    }

    let mut list: Vec<Monitor> = Vec::new();
    unsafe {
        let _ = EnumDisplayMonitors(None, None, Some(callback), LPARAM(&mut list as *mut _ as isize));
    }
    list
}

/// 显示器当前亮度（VCP 0x10）。
pub fn brightness_of(monitor: HMONITOR) -> Option<u32> {
    let _ = monitor;
    let mut physical = vec![PHYSICAL_MONITOR::default(); 1];
    unsafe {
        let mut count = 0u32;
        if GetNumberOfPhysicalMonitorsFromHMONITOR(monitor, &mut count).is_err() || count == 0 {
            return None;
        }
        physical = vec![PHYSICAL_MONITOR::default(); count as usize];
        if GetPhysicalMonitorsFromHMONITOR(monitor, &mut physical).is_err() {
            return None;
        }
        let handle = physical[0].hPhysicalMonitor;
        let mut current = 0u32;
        let mut maximum = 0u32;
        let result =
            GetVCPFeatureAndVCPFeatureReply(handle, 0x10, None, &mut current, Some(&mut maximum));
        let _ = DestroyPhysicalMonitors(&physical);
        (result != 0).then_some(current)
    }
}

/// 把亮度设成百分比（0-100）。
pub fn set_brightness(monitor: HMONITOR, percent: u32) -> bool {
    let mut physical;
    unsafe {
        let mut count = 0u32;
        if GetNumberOfPhysicalMonitorsFromHMONITOR(monitor, &mut count).is_err() || count == 0 {
            return false;
        }
        physical = vec![PHYSICAL_MONITOR::default(); count as usize];
        if GetPhysicalMonitorsFromHMONITOR(monitor, &mut physical).is_err() {
            return false;
        }
        let handle = physical[0].hPhysicalMonitor;
        // 先问亮度范围：有些屏是 0-100，有些是 0-255
        let mut current = 0u32;
        let mut maximum = 100u32;
        let _ = GetVCPFeatureAndVCPFeatureReply(handle, 0x10, None, &mut current, Some(&mut maximum));
        let maximum = maximum.max(1);
        let value = (percent.min(100) as f32 / 100.0 * maximum as f32).round() as u32;
        let ok = SetVCPFeature(handle, 0x10, value) != 0;
        let _ = DestroyPhysicalMonitors(&physical);
        ok
    }
}

// ---------------------------------------------------------------------------
// 亮度的异步 / 缓存路径（长按连续调亮度不卡主线程）
// ---------------------------------------------------------------------------

/// 每台显示器最近一次知道的亮度（0..100 浮点）和 VCP 最大值（100 或 255）。
///
/// 第一次碰到某台屏时同步读一次 VCP（几十毫秒，只此一次），之后长按连发
/// 直接在这上面加减，不再反复 `GetVCPFeatureAndVCPFeatureReply`。
static BRIGHT_STATE: Mutex<Option<HashMap<isize, (f32, u32)>>> = Mutex::new(None);

struct BrightJob {
    monitor: isize,
    raw: u32,
}

static BRIGHT_TX: OnceLock<mpsc::Sender<BrightJob>> = OnceLock::new();

/// 一次亮度调整的目标（首次同步写、之后异步写都用它算目标百分比）。
#[derive(Clone, Copy)]
enum BrightAdjust {
    Step { relative: bool, amount: i32 },
    Set(f32),
}

fn bright_target(current: f32, adjust: BrightAdjust) -> f32 {
    match adjust {
        BrightAdjust::Step {
            relative: true,
            amount,
        } => (current + amount as f32).clamp(0.0, 100.0),
        BrightAdjust::Step {
            relative: false,
            amount,
        } => (amount as f32).clamp(0.0, 100.0),
        BrightAdjust::Set(percent) => percent.clamp(0.0, 100.0),
    }
}

/// 首次调整某台屏：同步读当前亮度/VCP 上限（读不到就按 50% / 100 兜底），
/// 然后**同步写一次**确认这台屏的 DDC/CI 真的能写。
///
/// 写成功 → 返回 (目标百分比, VCP 最大值) 并让调用方缓存；
/// 写失败 → 返回 None（笔记本内屏这类 DDC 不通的，调用方回退 WMI）。
fn brightness_first(monitor: HMONITOR, adjust: BrightAdjust) -> Option<(f32, u32)> {
    unsafe {
        let mut count = 0u32;
        if GetNumberOfPhysicalMonitorsFromHMONITOR(monitor, &mut count).is_err() || count == 0 {
            return None;
        }
        let mut physical = vec![PHYSICAL_MONITOR::default(); count as usize];
        if GetPhysicalMonitorsFromHMONITOR(monitor, &mut physical).is_err() {
            return None;
        }
        let handle = physical[0].hPhysicalMonitor;
        let mut current = 0u32;
        let mut maximum = 0u32;
        let read = GetVCPFeatureAndVCPFeatureReply(
            handle,
            0x10,
            None,
            &mut current,
            Some(&mut maximum),
        );
        let (current_percent, max) = if read != 0 && maximum > 0 {
            (
                (current.min(maximum) as f32 * 100.0 / maximum as f32).clamp(0.0, 100.0),
                maximum,
            )
        } else {
            (50.0, 100u32)
        };
        let target = bright_target(current_percent, adjust);
        let raw = (target / 100.0 * max as f32).round().clamp(0.0, max as f32) as u32;
        let ok = SetVCPFeature(handle, 0x10, raw) != 0;
        let _ = DestroyPhysicalMonitors(&physical);
        if ok {
            Some((target, max))
        } else {
            None
        }
    }
}

fn bright_raw(percent: f32, max: u32) -> u32 {
    (percent.clamp(0.0, 100.0) / 100.0 * max as f32)
        .round()
        .clamp(0.0, max as f32) as u32
}

/// 后台线程：DDC/CI 写亮度。每次醒来把队列里积压的同屏任务合并成最后一个目标值，
/// 再用常驻的物理显示器句柄写一次 —— 主线程永远不等 DDC 的几十毫秒。
fn bright_send(job: BrightJob) {
    let tx = BRIGHT_TX.get_or_init(|| {
        let (tx, rx) = mpsc::channel::<BrightJob>();
        let _ = std::thread::Builder::new()
            .name("runany-brightness".into())
            .spawn(move || {
                let mut sessions: HashMap<isize, Vec<PHYSICAL_MONITOR>> = HashMap::new();
                let mut pending: Vec<BrightJob> = Vec::new();
                while let Ok(first) = rx.recv() {
                    pending.push(first);
                    while let Ok(job) = rx.try_recv() {
                        pending.push(job);
                    }
                    let mut latest: Vec<BrightJob> = Vec::new();
                    for job in pending.drain(..) {
                        if let Some(slot) = latest.iter_mut().find(|j| j.monitor == job.monitor) {
                            slot.raw = job.raw;
                        } else {
                            latest.push(job);
                        }
                    }
                    for job in latest {
                        if !bright_write(job.monitor, job.raw, &mut sessions) {
                            // 写失败（句柄失效 / 屏不支持）：丢掉缓存，下次重新探测
                            {
                                let mut guard = BRIGHT_STATE
                                    .lock()
                                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                                if let Some(map) = guard.as_mut() {
                                    map.remove(&job.monitor);
                                }
                            }
                            crate::runlog::note(&format!(
                                "[bright] DDC 写入失败 mon={} raw={}",
                                job.monitor, job.raw
                            ));
                        }
                    }
                }
            });
        tx
    });
    let _ = tx.send(job);
}

fn bright_write(
    monitor_key: isize,
    raw: u32,
    sessions: &mut HashMap<isize, Vec<PHYSICAL_MONITOR>>,
) -> bool {
    unsafe {
        if !sessions.contains_key(&monitor_key) {
            let monitor = HMONITOR(monitor_key as *mut core::ffi::c_void);
            let mut count = 0u32;
            if GetNumberOfPhysicalMonitorsFromHMONITOR(monitor, &mut count).is_err() || count == 0
            {
                return false;
            }
            let mut physical = vec![PHYSICAL_MONITOR::default(); count as usize];
            if GetPhysicalMonitorsFromHMONITOR(monitor, &mut physical).is_err() {
                return false;
            }
            sessions.insert(monitor_key, physical);
        }
        let handle = match sessions.get(&monitor_key) {
            Some(list) => list[0].hPhysicalMonitor,
            None => return false,
        };
        if SetVCPFeature(handle, 0x10, raw) != 0 {
            return true;
        }
        if let Some(old) = sessions.remove(&monitor_key) {
            let _ = DestroyPhysicalMonitors(&old);
        }
        false
    }
}

/// 把亮度设成百分比（0-100）。
///
/// 每台屏第一次同步写一次（顺便确认 DDC 能写、读上限/当前值），之后主线程
/// 只更新缓存并把目标值丢给后台合并线程 —— 不再等 DDC 那几十毫秒。
/// 返回 `None` = 这台屏 DDC/CI 写不通（调用方可以回退 WMI）。
pub fn brightness_set(monitor: HMONITOR, percent: f32) -> Option<f32> {
    let key = monitor.0 as isize;
    let percent = percent.clamp(0.0, 100.0);
    let cached = {
        let mut guard = BRIGHT_STATE
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let map = guard.get_or_insert_with(HashMap::new);
        if let Some((_, max)) = map.get(&key).copied() {
            map.insert(key, (percent, max));
            Some(max)
        } else {
            None
        }
    };
    if let Some(max) = cached {
        bright_send(BrightJob {
            monitor: key,
            raw: bright_raw(percent, max),
        });
        return Some(percent);
    }
    let (target, max) = brightness_first(monitor, BrightAdjust::Set(percent))?;
    {
        let mut guard = BRIGHT_STATE
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let map = guard.get_or_insert_with(HashMap::new);
        map.insert(key, (target, max));
    }
    Some(target)
}

/// 按 `+5` / `-5` / `50` 调亮度：相对值在缓存的当前亮度上加减。
///
/// 长按连发走这里 —— 命中缓存后只是 O(1) 计算 + 入队，不碰 DDC 读，
/// 也不等 DDC 写；显示器那边由后台线程合并追到最新目标值。
pub fn brightness_step(monitor: HMONITOR, relative: bool, amount: i32) -> Option<f32> {
    let key = monitor.0 as isize;
    let adjust = BrightAdjust::Step { relative, amount };
    let cached = {
        let mut guard = BRIGHT_STATE
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let map = guard.get_or_insert_with(HashMap::new);
        if let Some((current, max)) = map.get(&key).copied() {
            let target = bright_target(current, adjust);
            map.insert(key, (target, max));
            Some((target, max))
        } else {
            None
        }
    };
    if let Some((target, max)) = cached {
        bright_send(BrightJob {
            monitor: key,
            raw: bright_raw(target, max),
        });
        return Some(target);
    }
    let (target, max) = brightness_first(monitor, adjust)?;
    {
        let mut guard = BRIGHT_STATE
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let map = guard.get_or_insert_with(HashMap::new);
        map.insert(key, (target, max));
    }
    Some(target)
}

/// 解析亮度指令：`+10` / `-10` / `50` / `50%`。
pub fn parse_brightness_step(text: &str) -> Option<(bool, i32)> {
    let cleaned = text.trim().trim_end_matches('%').trim();
    if cleaned.is_empty() {
        return None;
    }
    let relative = cleaned.starts_with('+') || cleaned.starts_with('-');
    let value: f32 = cleaned.parse().ok()?;
    Some((relative, value.round() as i32))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 把 `+2` / `-2` / `30` / `50%` / `mute` 这些写法都认出来。
    #[test]
    fn volume_step_parsing() {
        assert_eq!(parse_volume_step("+2"), Some(VolumeStep::Delta(2)));
        assert_eq!(parse_volume_step("-2"), Some(VolumeStep::Delta(-2)));
        assert_eq!(parse_volume_step("30"), Some(VolumeStep::Absolute(30)));
        assert_eq!(parse_volume_step("50%"), Some(VolumeStep::Absolute(50)));
        assert_eq!(parse_volume_step("mute"), Some(VolumeStep::Mute));
        assert_eq!(parse_volume_step("静音"), Some(VolumeStep::Mute));
        assert_eq!(parse_volume_step("unmute"), Some(VolumeStep::Unmute));
        assert_eq!(parse_volume_step("toggle"), Some(VolumeStep::ToggleMute));
        assert_eq!(parse_volume_step("abc"), None);
    }

    #[test]
    fn brightness_step_parsing() {
        assert_eq!(parse_brightness_step("+10"), Some((true, 10)));
        assert_eq!(parse_brightness_step("-10%"), Some((true, -10)));
        assert_eq!(parse_brightness_step("50"), Some((false, 50)));
    }

    /// 本机有没有能读的音量（没有音频设备时跳过）。
    #[test]
    fn volume_is_readable() {
        match volume() {
            Some(value) => assert!((0.0..=1.0).contains(&value), "音量应在 0~1，实际 {value}"),
            None => eprintln!("[audiovol] 没有默认播放设备，跳过"),
        }
    }

    /// 显示器列表 + 亮度读一下（DDC/CI 不一定每台都支持）。
    #[test]
    fn monitors_and_brightness() {
        let list = monitors();
        assert!(!list.is_empty(), "至少应该枚举到一台显示器");
        for monitor in &list {
            let current = brightness_of(monitor.handle);
            eprintln!(
                "[audiovol] {} 主屏={} 区域={:?} 亮度={:?}",
                monitor.name, monitor.primary, monitor.rect, current
            );
        }
    }
}
