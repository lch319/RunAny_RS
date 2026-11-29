//! 文件 / 文件夹的**系统原生右键菜单**（资源管理器里那一份）。
//!
//! 走 COM：`SHParseDisplayName` → `SHBindToParent(IShellFolder)` →
//! `GetUIObjectOf(IID_IContextMenu)` → `QueryContextMenu` →
//! `TrackPopupMenuEx`（阻塞，跑在自己的消息循环里）→ `InvokeCommand`。
//!
//! 三点注意：
//! 1. **必须在独立线程 + STA** 里跑。`TrackPopupMenuEx` 会阻塞到用户选完，
//!    放在 UI 线程里整个窗口都会卡死。
//! 2. `windows-sys` 只有 Win32 函数、**没有 COM 接口定义**，所以 vtable 结构
//!    在这里手写（`IContextMenu` 只要前 6 个函数，`IShellFolder` 只要前 11 个）。
//! 3. 全程 `unsafe`，任何一步失败就安静退出 —— 宁可菜单不出来，
//!    也不能把主程序带崩。

use std::ffi::c_void;

use windows_sys::core::GUID;
use windows_sys::Win32::Foundation::{HWND, POINT};
use windows_sys::Win32::System::Com::{
    CoInitializeEx, CoTaskMemFree, CoUninitialize, COINIT_APARTMENTTHREADED,
};
use windows_sys::Win32::UI::Shell::Common::ITEMIDLIST;
use windows_sys::Win32::UI::Shell::{
    SHBindToParent, SHParseDisplayName, CMINVOKECOMMANDINFO,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CreatePopupMenu, CreateWindowExW, DestroyMenu, DestroyWindow, GetCursorPos, PostMessageW, SetForegroundWindow,
    TrackPopupMenuEx, SW_SHOWNORMAL, TPM_LEFTALIGN, TPM_RETURNCMD, TPM_RIGHTBUTTON,
    WM_NULL, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP,
};

/// `IID_IShellFolder` = {000214E6-0000-0000-C000-000000000046}
const IID_ISHELLFOLDER: GUID = GUID {
    data1: 0x0002_14E6,
    data2: 0,
    data3: 0,
    data4: [0xC0, 0, 0, 0, 0, 0, 0, 0x46],
};

/// `IID_IContextMenu` = {000214E4-0000-0000-C000-000000000046}
const IID_ICONTEXTMENU: GUID = GUID {
    data1: 0x0002_14E4,
    data2: 0,
    data3: 0,
    data4: [0xC0, 0, 0, 0, 0, 0, 0, 0x46],
};

/// `CMF_NORMAL`：资源管理器里普通右键看到的那一套。
const CMF_NORMAL: u32 = 0x0000_0000;
/// 自定义命令号的起点（`QueryContextMenu` 从它开始编号）。
const ID_FIRST: u32 = 1;

// ---------------------------------------------------------------------------
// 手写的 vtable（只写用得到的那几个，前面的顺序必须和 COM 头文件一致）
// ---------------------------------------------------------------------------

type Hr = i32;

#[repr(C)]
struct IUnknownVtbl {
    query_interface: usize,
    add_ref: usize,
    release: unsafe extern "system" fn(*mut c_void) -> u32,
}

#[repr(C)]
struct IShellFolderVtbl {
    query_interface: usize,
    add_ref: usize,
    release: unsafe extern "system" fn(*mut c_void) -> u32,
    parse_display_name: usize,
    enum_objects: usize,
    bind_to_object: usize,
    bind_to_storage: usize,
    compare_ids: usize,
    create_view_object: usize,
    get_attributes_of: usize,
    get_ui_object_of: unsafe extern "system" fn(
        *mut c_void,
        HWND,
        u32,
        *mut *const ITEMIDLIST,
        *const GUID,
        *mut c_void,
        *mut *mut c_void,
    ) -> Hr,
}

#[repr(C)]
struct IContextMenuVtbl {
    query_interface: usize,
    add_ref: usize,
    release: unsafe extern "system" fn(*mut c_void) -> u32,
    // (this, hmenu, indexMenu, idCmdFirst, idCmdLast, uFlags)
    query_context_menu: unsafe extern "system" fn(
        *mut c_void,
        *mut c_void,
        u32,
        u32,
        u32,
        u32,
    ) -> Hr,
    invoke_command: unsafe extern "system" fn(*mut c_void, *const CMINVOKECOMMANDINFO) -> Hr,
}

/// 在 `(x, y)`（物理像素）给 `path` 弹系统右键菜单。
///
/// `owner` 是我们的搜索窗（TOPMOST）—— 传它进去，菜单才会显示在它**上面**。
pub fn show(owner: isize, path: String, x: i32, y: i32) {
    if std::env::var_os("GPUI_MENU_DEBUG_SHELLMENU").is_some() {
        eprintln!("[shell-menu] show owner={owner} path={path} at ({x},{y})");
    }
    BUSY.store(true, std::sync::atomic::Ordering::SeqCst);
    std::thread::spawn(move || {
        unsafe {
            if CoInitializeEx(std::ptr::null(), COINIT_APARTMENTTHREADED as u32) >= 0 {
                populate_and_track(owner, &path, x, y);
                CoUninitialize();
            }
        }
        BUSY.store(false, std::sync::atomic::Ordering::SeqCst);
    });
}

/// 菜单正开着吗 —— 开着的时候不能让「点外面关闭」把搜索框收掉
/// （菜单一关，用户点的那一下算「点到外面」，窗口就没了）。
static BUSY: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

pub fn is_busy() -> bool {
    BUSY.load(std::sync::atomic::Ordering::SeqCst)
}

/// 光标位置（物理像素）。
pub fn cursor_point() -> (i32, i32) {
    let mut point = POINT { x: 0, y: 0 };
    unsafe {
        GetCursorPos(&mut point);
    }
    (point.x, point.y)
}

unsafe fn populate_and_track(owner: isize, path: &str, x: i32, y: i32) {
    let wide: Vec<u16> = path.encode_utf16().chain(std::iter::once(0)).collect();

    // 1) 路径 → PIDL
    let mut pidl: *mut ITEMIDLIST = std::ptr::null_mut();
    let mut attrs: u32 = 0;
    let hr = SHParseDisplayName(wide.as_ptr(), std::ptr::null_mut(), &mut pidl, 0, &mut attrs);
    if hr < 0 || pidl.is_null() {
        if std::env::var_os("GPUI_MENU_DEBUG_SHELLMENU").is_some() {
            eprintln!("[shell-menu] SHParseDisplayName 失败 hr=0x{hr:08x} path={path}");
        }
        return;
    }

    // 2) 拆成「父文件夹的 IShellFolder」+「最后那一段 PIDL」
    let mut folder: *mut c_void = std::ptr::null_mut();
    let mut child: *mut ITEMIDLIST = std::ptr::null_mut();
    let hr = SHBindToParent(pidl, &IID_ISHELLFOLDER, &mut folder, &mut child);
    if hr < 0 || folder.is_null() {
        CoTaskMemFree(pidl as *const c_void);
        return;
    }

    // 3) 拿 IContextMenu
    let mut ctx: *mut c_void = std::ptr::null_mut();
    let mut apidl = [child as *const ITEMIDLIST];
    let vtbl = &*((*(folder as *mut *const IShellFolderVtbl)).as_ref().unwrap());
    let hr = (vtbl.get_ui_object_of)(
        folder,
        owner as HWND,
        1,
        apidl.as_mut_ptr(),
        &IID_ICONTEXTMENU,
        std::ptr::null_mut(),
        &mut ctx,
    );
    release(folder);
    if hr < 0 || ctx.is_null() {
        if std::env::var_os("GPUI_MENU_DEBUG_SHELLMENU").is_some() {
            eprintln!("[shell-menu] GetUIObjectOf 失败 hr=0x{hr:08x}");
        }
        CoTaskMemFree(pidl as *const c_void);
        return;
    }

    if std::env::var_os("GPUI_MENU_DEBUG_SHELLMENU").is_some() {
        eprintln!("[shell-menu] 拿到 IContextMenu，开始 QueryContextMenu");
    }
    // 4) 组菜单
    let menu = CreatePopupMenu();
    let vtbl = &*((*(ctx as *mut *const IContextMenuVtbl)).as_ref().unwrap());
    let hr = (vtbl.query_context_menu)(ctx, menu, 0, ID_FIRST, 0x7FFF, CMF_NORMAL);
    if std::env::var_os("GPUI_MENU_DEBUG_SHELLMENU").is_some() {
        let count = windows_sys::Win32::UI::WindowsAndMessaging::GetMenuItemCount(menu);
        eprintln!("[shell-menu] QueryContextMenu hr=0x{hr:08x} 条目={count}");
    }
    if hr < 0 {
        DestroyMenu(menu);
        release(ctx);
        CoTaskMemFree(pidl as *const c_void);
        return;
    }

    // 5) 弹出来等用户点（阻塞，直到菜单关闭）
    //
    // owner 必须是**本线程**的窗口：拿 GPUI 主线程的窗口当 owner，菜单会立刻返回 0、
    // 什么都不显示（实测）。这里临时建一个不可见的 popup 当挂靠点。
    let class: Vec<u16> = "STATIC\u{0}".encode_utf16().collect();
    let window = CreateWindowExW(
        WS_EX_TOOLWINDOW | WS_EX_TOPMOST,
        class.as_ptr(),
        std::ptr::null(),
        WS_POPUP,
        -32000,
        -32000,
        1,
        1,
        std::ptr::null_mut(),
        std::ptr::null_mut(),
        std::ptr::null_mut(),
        std::ptr::null_mut(),
    );
    let anchor = if window.is_null() { owner as HWND } else { window };
    if window.is_null() {
        eprintln!("[shell-menu] 建临时窗口失败，退回用搜索窗当 owner");
    }
    // 菜单要求 owner 是**可见**窗口：只 CreateWindowEx 不 Show，TrackPopupMenuEx 会
    // 立刻返回 0（实测：条目 25 个、前台也对得上，就是不显示）。放到屏幕外显示即可。
    if !window.is_null() {
        windows_sys::Win32::UI::WindowsAndMessaging::ShowWindow(
            anchor,
            windows_sys::Win32::UI::WindowsAndMessaging::SW_SHOWNOACTIVATE,
        );
    }
    // 菜单要「自己的窗口是前台」才正常响应点外面关闭
    SetForegroundWindow(anchor);
    if std::env::var_os("GPUI_MENU_DEBUG_SHELLMENU").is_some() {
        let fg = windows_sys::Win32::UI::WindowsAndMessaging::GetForegroundWindow();
        eprintln!(
            "[shell-menu] anchor={anchor:?} fg={fg:?} 是否同一窗口={}",
            fg == anchor
        );
    }

    let command = TrackPopupMenuEx(
        menu,
        TPM_RETURNCMD | TPM_LEFTALIGN | TPM_RIGHTBUTTON,
        x,
        y,
        anchor,
        std::ptr::null(),
    );
    if !window.is_null() {
        // 菜单关掉之后系统还要一条消息收尾，不然可能残留一个幽灵菜单
        PostMessageW(anchor, WM_NULL, 0, 0);
        DestroyWindow(anchor);
    }

    if std::env::var_os("GPUI_MENU_DEBUG_SHELLMENU").is_some() {
        eprintln!("[shell-menu] TrackPopupMenuEx 返回 {command}");
    }
    // 6) 点了就执行那一条
    if command != 0 {
        let mut info: CMINVOKECOMMANDINFO = std::mem::zeroed();
        info.cbSize = std::mem::size_of::<CMINVOKECOMMANDINFO>() as u32;
        info.hwnd = owner as HWND;
        // MAKEINTRESOURCE：把「序号」当指针塞进去
        info.lpVerb = (command as u32 - ID_FIRST) as usize as *const u8;
        info.nShow = SW_SHOWNORMAL;
        let hr = (vtbl.invoke_command)(ctx, &info);
        if hr < 0 {
            eprintln!("[shell-menu] InvokeCommand 失败 hr=0x{hr:08x}");
        }
    }

    DestroyMenu(menu);
    release(ctx);
    CoTaskMemFree(pidl as *const c_void);
}

/// 走 `IUnknown::Release`（vtable 第 3 个函数）。
unsafe fn release(object: *mut c_void) {
    if object.is_null() {
        return;
    }
    let vtbl = &*((*(object as *mut *const IUnknownVtbl)).as_ref().unwrap());
    (vtbl.release)(object);
}
