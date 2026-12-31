//! 一点点 Win32 胶水（仅 Windows 编译）。
//!
//! GPUI 0.2 没有暴露窗口的裸句柄，也不支持"移动窗口"和"圆角"，所以这里自己补：
//! 1. `zed_window_handles()` 枚举本进程的 GPUI 窗口（类名 `Zed::Window`），
//!    在创建窗口前后各取一次做差集，就拿到了新窗口的 HWND；
//! 2. `set_rounded_corners()` 让 DWM 按系统圆角裁窗口（Win11 起有效，
//!    这是唯一能拿到**真正抗锯齿透明圆角**的办法）；
//! 3. `move_window()` 用 SetWindowPos 挪窗口位置——`window.resize()` 只能改尺寸，
//!    不能改位置，而行对齐要求子菜单跟着父项换行。

/// 把逻辑像素坐标换成物理像素（SetWindowPos 用物理像素）。
pub fn px_to_physical(value: f32, scale: f32) -> i32 {
    (value * scale).round() as i32
}

/// 自己注入的按键都打上这个记号（`dwExtraInfo`）。
///
/// 热字符串的键盘钩子会看到**所有**按键，包括我们为了「删掉触发词 / 打出替换文本」
/// 注入的那些 —— 不打个记号，注入的字符会被当成用户输入记进缓冲区，
/// 于是替换文本自己又去匹配一遍短语（轻则提示乱跳，重则无限替换）。
const INJECT_MAGIC: usize = 0x5255_4E41; // "RUNA"

/// 键盘钩子里一条按键的原始信息（已经剥掉了 Win32 的结构体细节）。
#[derive(Clone, Copy, Debug)]
pub struct RawKey {
    /// 虚拟键码（`VK_BACK` 之类）
    pub vk: u16,
    /// 是不是按下（抬起的那些热字符串不关心）
    pub down: bool,
    /// Shift 压着没有（数字键上面那排符号要它才认得对）
    pub shift: bool,
}

/// 鼠标钩子里一条事件的原始信息（只看「按下」和滚轮，移动不往上报）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RawMouse {
    /// 按下的是哪个键（`None` = 这条是滚轮）
    pub button: Option<MouseKind>,
    /// 滚轮方向：正 = 往上滚，负 = 往下滚
    pub wheel: i32,
}

/// 鼠标上能被当成「主键」按的那几个位置。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MouseKind {
    Left,
    Right,
    Middle,
    /// 侧键（靠近手掌那两个）
    X1,
    X2,
}

/// 剪贴板的一份快照：每种格式的原始字节。
///
/// 弹出菜单前要「注入一次 Ctrl+C」把选中内容拿出来，而 Ctrl+C 会覆盖用户的剪贴板；
/// 抓完必须按这份快照原样放回去，否则用户复制的东西就没了。
///
/// 另外它还兼任「再复制一次」的原料：点菜单第一项时把抓取那一刻的快照写回剪贴板，
/// 文件 / 图片 / 富文本就都是原样回去的，不用自己拼格式。
#[derive(Default)]
pub struct ClipboardBackup {
    /// 能读成字节的格式（内存块）；还原剪贴板就靠这一份
    entries: Vec<(u32, Vec<u8>)>,
    /// 剪贴板里出现过的**全部**格式号。
    /// 位图句柄那几种（CF_BITMAP 之类）读不了字节，但「有没有」本身有用 —— 判定类型要用。
    formats: Vec<u32>,
}

impl ClipboardBackup {
    /// 剪贴板里有这个格式吗（读不出字节的也算）。
    pub fn has_format(&self, format: u32) -> bool {
        format != 0 && self.formats.contains(&format)
    }

    /// 这个格式的原始字节（只有内存块格式才有）。
    pub fn bytes(&self, format: u32) -> Option<&[u8]> {
        self.entries
            .iter()
            .find(|(id, _)| *id == format)
            .map(|(_, bytes)| bytes.as_slice())
    }

    /// 手工拼一份快照（测试 `selection::detect` / 诊断用）。
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn from_raw(entries: Vec<(u32, Vec<u8>)>, formats: Vec<u32>) -> Self {
        Self { entries, formats }
    }
}

impl std::fmt::Debug for ClipboardBackup {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // 别把几 MB 的图片字节打到日志里
        write!(f, "ClipboardBackup({:?})", self.formats)
    }
}

// ---- 剪贴板格式号（winuser.h）----
// 放在模块级是因为 `selection::detect()` 要拿它们判断「这是什么类型」。

/// ANSI 文本
pub const CF_TEXT: u32 = 1;
/// 位图句柄（读不了字节，只能当「有没有图片」的旁证）
pub const CF_BITMAP: u32 = 2;
/// 设备无关位图（大多数程序复制图片时给这个）
pub const CF_DIB: u32 = 8;
/// 宽字符文本
pub const CF_UNICODETEXT: u32 = 13;
/// 文件列表（资源管理器里复制文件）
pub const CF_HDROP: u32 = 15;
/// 带 alpha 的 DIB
pub const CF_DIBV5: u32 = 17;

/// 查一个自定义格式号（`"PNG"` 这种没有固定编号，编号由系统发）。
/// 同一个名字在同一台机器上永远拿到同一个号，所以可以当场注册当场用。
pub fn registered_format(name: &str) -> u32 {
    #[cfg(windows)]
    {
        let wide: Vec<u16> = name.encode_utf16().chain(std::iter::once(0)).collect();
        unsafe { windows_sys::Win32::System::DataExchange::RegisterClipboardFormatW(wide.as_ptr()) }
    }
    #[cfg(not(windows))]
    {
        let _ = name;
        0
    }
}

/// `CF_UNICODETEXT` 的字节 → 字符串（读到第一个 `\0` 为止）。
pub fn parse_wide_text(bytes: &[u8]) -> String {
    let units: Vec<u16> = bytes
        .chunks_exact(2)
        .map(|chunk| u16::from_le_bytes([chunk[0], chunk[1]]))
        .take_while(|unit| *unit != 0)
        .collect();
    String::from_utf16_lossy(&units)
}

/// `CF_TEXT` 的字节 → 字符串（ANSI；按 UTF-8 解，解不了就 lossy）。
pub fn parse_ansi_text(bytes: &[u8]) -> String {
    let end = bytes
        .iter()
        .position(|byte| *byte == 0)
        .unwrap_or(bytes.len());
    String::from_utf8_lossy(&bytes[..end]).to_string()
}

/// 本地时间（占位符 `{date}` / `{time}` 用）。
#[derive(Clone, Copy, Debug, Default)]
pub struct LocalTime {
    pub year: u16,
    pub month: u16,
    pub day: u16,
    pub hour: u16,
    pub minute: u16,
    pub second: u16,
}

/// 解析 `CF_HDROP`：`DROPFILES` 头 + 一串以 NUL 结尾的路径（UTF-16 或 ANSI）。
///
/// 结构长这样（20 字节头，`pFiles` 是路径区的偏移）：
/// `pFiles(DWORD) pt(POINT) fNC(BOOL) fWide(BOOL)`。
/// 不用 `DragQueryFileW` 是为了少开一个 Shell 的 feature —— 这个格式简单到可以直接读。
pub fn parse_dropfiles(bytes: &[u8]) -> Vec<String> {
    if bytes.len() < 20 {
        return Vec::new();
    }
    let offset = u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]) as usize;
    if offset < 20 || offset >= bytes.len() {
        return Vec::new();
    }
    let wide = i32::from_le_bytes([bytes[16], bytes[17], bytes[18], bytes[19]]) != 0;
    let body = &bytes[offset..];
    let mut out: Vec<String> = Vec::new();
    if wide {
        let mut units: Vec<u16> = Vec::new();
        for chunk in body.chunks_exact(2) {
            let unit = u16::from_le_bytes([chunk[0], chunk[1]]);
            if unit == 0 {
                if units.is_empty() {
                    break; // 两个 NUL = 结束
                }
                out.push(String::from_utf16_lossy(&units));
                units.clear();
            } else {
                units.push(unit);
            }
        }
    } else {
        let mut current: Vec<u8> = Vec::new();
        for byte in body {
            if *byte == 0 {
                if current.is_empty() {
                    break;
                }
                out.push(String::from_utf8_lossy(&current).to_string());
                current.clear();
            } else {
                current.push(*byte);
            }
        }
    }
    out
}

/// 从 `CF_DIB` 的 `BITMAPINFOHEADER` 里读宽高（只用来在菜单第一项上写个「1024×768」）。
pub fn parse_dib_size(bytes: &[u8]) -> Option<(u32, u32)> {
    if bytes.len() < 12 {
        return None;
    }
    let header = u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]);
    if header == 12 {
        // BITMAPCOREHEADER：宽高是 u16
        let w = u16::from_le_bytes([bytes[4], bytes[5]]) as u32;
        let h = u16::from_le_bytes([bytes[6], bytes[7]]) as u32;
        return (w > 0 && h > 0).then_some((w, h));
    }
    let w = i32::from_le_bytes([bytes[4], bytes[5], bytes[6], bytes[7]]);
    let h = i32::from_le_bytes([bytes[8], bytes[9], bytes[10], bytes[11]]);
    // 高度为负 = 自上而下存的位图，取绝对值
    let (w, h) = (w.unsigned_abs(), h.unsigned_abs());
    (w > 0 && h > 0).then_some((w, h))
}

/// 从 PNG 的 `IHDR` 块里读宽高（浏览器「复制图片」常常只给 PNG，不给 DIB）。
pub fn parse_png_size(bytes: &[u8]) -> Option<(u32, u32)> {
    if bytes.len() < 24 || &bytes[12..16] != b"IHDR" {
        return None;
    }
    let w = u32::from_be_bytes([bytes[16], bytes[17], bytes[18], bytes[19]]);
    let h = u32::from_be_bytes([bytes[20], bytes[21], bytes[22], bytes[23]]);
    (w > 0 && h > 0).then_some((w, h))
}



#[cfg(windows)]
mod imp {
    #[link(name = "user32")]
    extern "system" {
        #[link_name = "GetDpiForWindow"]
        fn dpi_for_window(hwnd: HWND) -> u32;
    }


    #[link(name = "winhttp")]
    extern "system" {
        fn WinHttpOpen(
            agent: *const u16,
            access_type: u32,
            proxy: *const u16,
            bypass: *const u16,
            flags: u32,
        ) -> *mut std::ffi::c_void;
        fn WinHttpConnect(session: *mut std::ffi::c_void, server: *const u16, port: u16, reserved: u32)
            -> *mut std::ffi::c_void;
        fn WinHttpOpenRequest(
            connect: *mut std::ffi::c_void,
            verb: *const u16,
            object: *const u16,
            version: *const u16,
            referrer: *const u16,
            accept_types: *const *const u16,
            flags: u32,
        ) -> *mut std::ffi::c_void;
        fn WinHttpSendRequest(
            request: *mut std::ffi::c_void,
            headers: *const u16,
            headers_len: u32,
            optional: *mut std::ffi::c_void,
            optional_len: u32,
            total_len: u32,
            context: usize,
        ) -> i32;
        fn WinHttpReceiveResponse(request: *mut std::ffi::c_void, reserved: *mut std::ffi::c_void) -> i32;
        fn WinHttpQueryHeaders(
            request: *mut std::ffi::c_void,
            info_level: u32,
            name: *const u16,
            buffer: *mut std::ffi::c_void,
            buffer_len: *mut u32,
            index: *mut u32,
        ) -> i32;
        fn WinHttpReadData(
            request: *mut std::ffi::c_void,
            buffer: *mut std::ffi::c_void,
            to_read: u32,
            read: *mut u32,
        ) -> i32;
        fn WinHttpSetTimeouts(
            session: *mut std::ffi::c_void,
            resolve: i32,
            connect: i32,
            send: i32,
            receive: i32,
        ) -> i32;
        fn WinHttpSetOption(
            handle: *mut std::ffi::c_void,
            option: u32,
            buffer: *const std::ffi::c_void,
            buffer_len: u32,
        ) -> i32;
        fn WinHttpCloseHandle(handle: *mut std::ffi::c_void) -> i32;
    }

    use std::ffi::c_void;

    use super::{MouseKind, RawKey, RawMouse, INJECT_MAGIC};

    use windows_sys::Win32::Foundation::{
        BOOL, CloseHandle, HANDLE, HWND, LPARAM, POINT, RECT, SYSTEMTIME,
    };
    use windows_sys::Win32::Graphics::Dwm::DwmSetWindowAttribute;
    use windows_sys::Win32::Graphics::Gdi::{
        ClientToScreen, CreateCompatibleDC, CreateRoundRectRgn, DeleteDC, DeleteObject, GetDIBits,
        GetMonitorInfoW, MonitorFromPoint, SetWindowRgn, BITMAP, BITMAPINFO, BITMAPINFOHEADER,
        BI_RGB, DIB_RGB_COLORS, HBITMAP, HGDIOBJ, MONITORINFO, MONITOR_DEFAULTTONEAREST,
    };
    use windows_sys::Win32::System::DataExchange::{
        CloseClipboard, EmptyClipboard, EnumClipboardFormats, GetClipboardData,
        GetClipboardSequenceNumber, IsClipboardFormatAvailable, OpenClipboard, SetClipboardData,
    };
    use windows_sys::Win32::System::Memory::{
        GlobalAlloc, GlobalLock, GlobalSize, GlobalUnlock, GMEM_MOVEABLE,
    };
    use windows_sys::Win32::System::SystemInformation::GetLocalTime;
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::ReleaseCapture;
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        CallNextHookEx, DestroyIcon, DispatchMessageW, EnumWindows, GetAncestor, GetClassNameW,
        GetClientRect, GetCursorPos, GetForegroundWindow, GetIconInfo, GetMessageW, GetTopWindow,
        GetWindow, GetWindowLongPtrW, GetWindowRect, GetWindowTextLengthW, GetWindowTextW,
        GetWindowThreadProcessId, IsIconic, IsWindowVisible, IsZoomed, PostMessageW,
        SetForegroundWindow, SW_MINIMIZE, SW_SHOWMAXIMIZED, SW_SHOWMINIMIZED, SW_SHOWNORMAL,
        WM_CLOSE, SetWindowLongPtrW, SetWindowPos, SetWindowsHookExW, ShowWindow,
        ShowWindowAsync, TranslateMessage, UnhookWindowsHookEx, WindowFromPoint, GA_ROOT,
        GW_HWNDNEXT, GW_OWNER,
        GWL_EXSTYLE, HICON, HWND_TOP, HWND_TOPMOST, ICONINFO, KBDLLHOOKSTRUCT, MSG, MSLLHOOKSTRUCT,
        SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SWP_NOZORDER, SWP_SHOWWINDOW, SW_HIDE, SW_RESTORE,
        SW_SHOWNOACTIVATE, WH_KEYBOARD_LL, WH_MOUSE_LL, WM_KEYDOWN, WM_SYSKEYDOWN,
        WS_EX_LAYERED,
    };
    use windows_sys::Win32::UI::Shell::{
        ExtractIconExW, ShellExecuteW, SHGetFileInfoW, SHFILEINFOW, SHGFI_ICON, SHGFI_LARGEICON,
    };

    /// DWM_WINDOW_CORNER_PREFERENCE
    const DWMWA_WINDOW_CORNER_PREFERENCE: u32 = 33;
    /// DWMWCP_ROUND
    const DWMWCP_ROUND: u32 = 2;

    const CLASS_NAME: &str = "Zed::Window";

    /// 系统版本是不是 Windows 11（build ≥ 22000）。
    /// 用 `ntdll!RtlGetVersion`：`GetVersionEx` 会被兼容性 manifest 骗成 6.2。
    fn is_windows_11() -> bool {
        use std::sync::OnceLock;
        use windows_sys::Win32::System::LibraryLoader::{GetModuleHandleA, GetProcAddress};
        use windows_sys::Win32::System::SystemInformation::OSVERSIONINFOW;

        static CACHE: OnceLock<bool> = OnceLock::new();
        *CACHE.get_or_init(|| {
            type RtlGetVersion = unsafe extern "system" fn(*mut OSVERSIONINFOW) -> i32;
            unsafe {
                let module = GetModuleHandleA(c"ntdll.dll".as_ptr() as *const u8);
                if module.is_null() {
                    return false;
                }
                let Some(addr) = GetProcAddress(module, c"RtlGetVersion".as_ptr() as *const u8)
                else {
                    return false;
                };
                let rtl_get_version: RtlGetVersion = std::mem::transmute(addr);
                let mut info: OSVERSIONINFOW = std::mem::zeroed();
                info.dwOSVersionInfoSize = std::mem::size_of::<OSVERSIONINFOW>() as u32;
                if rtl_get_version(&mut info) != 0 {
                    return false;
                }
                info.dwBuildNumber >= 22000
            }
        })
    }

    unsafe extern "system" fn enum_proc(hwnd: HWND, lparam: LPARAM) -> BOOL {
        let out = &mut *(lparam as *mut Found);
        let mut pid = 0u32;
        unsafe { GetWindowThreadProcessId(hwnd, &mut pid) };
        if pid != out.pid {
            return 1; // continue
        }
        let mut buf = [0u16; 128];
        let len = unsafe { GetClassNameW(hwnd, buf.as_mut_ptr(), buf.len() as i32) };
        if len > 0 {
            let name = String::from_utf16_lossy(&buf[..len as usize]);
            if name == CLASS_NAME {
                out.handles.push(hwnd as isize);
            }
        }
        1
    }

    struct Found {
        pid: u32,
        handles: Vec<isize>,
    }

    /// 当前进程里所有 GPUI 窗口的 HWND。
    pub fn zed_window_handles() -> Vec<isize> {
        let mut found = Found {
            pid: std::process::id(),
            handles: Vec::new(),
        };
        unsafe {
            EnumWindows(Some(enum_proc), &mut found as *mut Found as LPARAM);
        }
        found.handles
    }

    /// 枚举系统里装了的全部字体族（`EnumFontFamiliesExW`，按 `DEFAULT_CHARSET` 走）。
    ///
    /// 字体枚举是 GDI 的事：拿屏幕 DC，把所有字体族过一遍，回调里收 `lfFaceName`。
    /// 以 `@` 开头的名字是「竖排」变体，过滤掉免得列表里出现两遍。
    pub fn font_families() -> Vec<String> {
        use windows_sys::Win32::Graphics::Gdi::{
            EnumFontFamiliesExW, GetDC, ReleaseDC, DEFAULT_CHARSET, LOGFONTW, TEXTMETRICW,
        };

        unsafe extern "system" fn collect(
            logfont: *const LOGFONTW,
            _metric: *const TEXTMETRICW,
            _font_type: u32,
            lparam: LPARAM,
        ) -> i32 {
            let out = &mut *(lparam as *mut Vec<String>);
            let face = &(*logfont).lfFaceName;
            let len = face
                .iter()
                .position(|&unit| unit == 0)
                .unwrap_or(face.len());
            if len > 0 {
                let name = String::from_utf16_lossy(&face[..len]);
                if !name.starts_with('@') {
                    out.push(name);
                }
            }
            1 // 继续枚举
        }

        let mut names: Vec<String> = Vec::new();
        unsafe {
            let hdc = GetDC(std::ptr::null_mut());
            if hdc.is_null() {
                return names;
            }
            let mut logfont: LOGFONTW = std::mem::zeroed();
            logfont.lfCharSet = DEFAULT_CHARSET;
            EnumFontFamiliesExW(
                hdc,
                &logfont,
                Some(collect),
                &mut names as *mut Vec<String> as LPARAM,
                0,
            );
            ReleaseDC(std::ptr::null_mut(), hdc);
        }
        names
    }

    /// 把窗口抬到**置顶**层级的最上面（不改尺寸、不抢焦点）。
    ///
    /// 两件事都靠它解决：
    /// 1. 级联菜单的每一列都是独立窗口，如果只按顺序 ShowWindow，后显示的那一列
    ///    不一定压在前一列上面 —— 屏幕边缘把几列挤到同一个 x 时就会互相盖住。
    ///    摆完窗口后按层级从小到大各抬一次，第 N 列就一定在第 N-1 列上面。
    /// 2. 用 `HWND_TOPMOST` 而不是 `HWND_TOP`：`HWND_TOP` 只在**普通**窗口里
    ///    换位置，用户正在用的那个程序（尤其是最大化窗口）始终压在菜单上 ——
    ///    这就是「子菜单偶尔被其他窗口盖住 / 根本看不见」的原因。
    ///    菜单本身就是瞬时 UI，系统菜单也是置顶的，跟着来就对了。
    /// 抬到**普通层**的最上面（不进置顶层）。
    ///
    /// 搜索框输入时用这个：输入法候选窗在置顶层，菜单要是也置顶就会被压住
    /// （候选看不见）。普通层最上面已经足够压住用户原来的程序 —— 我们本来就是
    /// 前台窗口。
    pub fn raise_window_soft(hwnd: isize) {
        use windows_sys::Win32::UI::WindowsAndMessaging::{
            SetWindowPos, HWND_TOP, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE,
        };
        if hwnd == 0 {
            return;
        }
        unsafe {
            SetWindowPos(
                hwnd as HWND,
                HWND_TOP,
                0,
                0,
                0,
                0,
                SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
            )
        };
    }

    pub fn raise_window(hwnd: isize) {
        unsafe {
            SetWindowPos(
                hwnd as HWND,
                HWND_TOPMOST,
                0,
                0,
                0,
                0,
                SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
            )
        };
    }

    /// 把窗口抬到**普通窗口**里的最前面，但**不激活**它。
    ///
    /// 用途：从设置窗口点「打开菜单试试」时，菜单窗口一抢前台，设置窗口就被
    /// Windows 顺手沉到别的程序下面去了（它会重新排 z 序）。弹出菜单本身是
    /// TOPMOST，仍然压在上面，所以这里只要把设置窗口抬回普通窗口的最前就行。
    pub fn raise_above(hwnd: isize) {
        if hwnd == 0 {
            return;
        }
        unsafe {
            SetWindowPos(
                hwnd as HWND,
                HWND_TOP,
                0,
                0,
                0,
                0,
                SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_SHOWWINDOW,
            );
        }
    }

    /// 抬到最前面**并**把前台交给它（关菜单后把焦点还给用户原来的窗口）。
    pub fn bring_to_front(hwnd: isize) {
        if hwnd == 0 {
            return;
        }
        unsafe {
            SetWindowPos(
                hwnd as HWND,
                HWND_TOP,
                0,
                0,
                0,
                0,
                SWP_NOMOVE | SWP_NOSIZE | SWP_SHOWWINDOW,
            );
            SetForegroundWindow(hwnd as HWND);
        }
    }

    /// 只让 DWM 裁系统圆角（Win11 起有效；Win10 上什么都不做，窗口保持直角）。
    ///
    /// 设置窗口 / 编辑窗口用这个 —— Bolume 的窗口也是这么做的。**不设窗口区域**：
    /// `SetWindowRgn` 会把窗口形状改掉，`DefWindowProc` 的边框命中判定跟着变形，
    /// 拖边框改大小就时灵时不灵。宁可 Win10 上没圆角，也要保住原生缩放。
    pub fn native_round_corners(hwnd: isize) {
        if !is_windows_11() {
            return;
        }
        let value = DWMWCP_ROUND;
        unsafe {
            DwmSetWindowAttribute(
                hwnd as HWND,
                DWMWA_WINDOW_CORNER_PREFERENCE,
                &value as *const u32 as *const c_void,
                std::mem::size_of::<u32>() as u32,
            )
        };
    }

    /// 关掉 Win11 给窗口自动加的圆角（让窗口形状完全由自定义圆形区域决定）。
    ///
    /// 悬浮按钮的圆角半径是可在设置里调的（用 `SetWindowRgn` 区域实现）；不关掉
    /// DWM 的话它会再叠一层固定半径的圆角，和自定义半径对不上反而把形状弄怪。
    pub fn disable_dwm_round_corners(hwnd: isize) {
        if !is_windows_11() || hwnd == 0 {
            return;
        }
        /// DWMWCP_DONOTROUND
        const DWMWCP_DONOTROUND: u32 = 1;
        let value = DWMWCP_DONOTROUND;
        unsafe {
            DwmSetWindowAttribute(
                hwnd as HWND,
                DWMWA_WINDOW_CORNER_PREFERENCE,
                &value as *const u32 as *const c_void,
                std::mem::size_of::<u32>() as u32,
            )
        };
    }

    /// 清掉窗口的区域裁剪（恢复整块矩形形状）。
    pub fn clear_window_region(hwnd: isize) {
        if hwnd == 0 {
            return;
        }
        use windows_sys::Win32::Graphics::Gdi::SetWindowRgn;
        unsafe {
            SetWindowRgn(hwnd as HWND, std::ptr::null_mut(), 1);
        }
    }

    /// 圆角：Win11 交给 DWM（平滑抗锯齿）；Win10 没有这个能力，
    /// 退回「窗口区域裁剪」（边缘是硬裁剪，但确实是圆角，且不会露出直角像素）。
    /// `scale` 用于把逻辑半径换成物理像素。
    pub fn set_rounded_corners(hwnd: isize, scale: f32) {
        set_rounded_corners_with(hwnd, scale, crate::layout::radius());
    }

    /// 按**指定的高度**裁圆角区域（逻辑像素）：菜单列的高度可能比窗口矩形小
    /// （内容超长时要滚动），多出来的那截不该接点击 —— 用户点"看着空白"的地方
    /// 其实点在某一列被盖住的隐藏部分上，菜单就不会关。
    pub fn clip_region_size(hwnd: isize, width: f32, height: f32, radius: f32, scale: f32) {
        if hwnd == 0 || scale <= 0.0 {
            return;
        }
        use windows_sys::Win32::Foundation::POINT;
        use windows_sys::Win32::Graphics::Gdi::{
            ClientToScreen, CreateRectRgn, CreateRoundRectRgn, SetWindowRgn,
        };
        use windows_sys::Win32::UI::WindowsAndMessaging::GetWindowRect;
        unsafe {
            let handle = hwnd as HWND;
            let mut window = RECT { left: 0, top: 0, right: 0, bottom: 0 };
            GetWindowRect(handle, &mut window);
            let mut origin = POINT { x: 0, y: 0 };
            ClientToScreen(handle, &mut origin);
            let inset_x = origin.x - window.left;
            let inset_y = origin.y - window.top;
            let w = (width * scale).round().max(1.0) as i32;
            let h = (height * scale).round().max(1.0) as i32;
            let r = (radius * scale).round().max(0.0) as i32;
            let region = if r <= 0 {
                CreateRectRgn(inset_x, inset_y, inset_x + w + 1, inset_y + h + 1)
            } else {
                CreateRoundRectRgn(inset_x, inset_y, inset_x + w + 1, inset_y + h + 1, r * 2, r * 2)
            };
            if !region.is_null() {
                SetWindowRgn(handle, region, 1);
            }
        }
    }

    /// 建一个命名事件（手动重置）并**等它**（毫秒超时；`true` = 被触发了）。
    ///
    /// 命令行转发用：主实例等它，新进程 `signal_command_event` 叫醒。
    pub fn wait_command_event(name: &str, timeout_ms: u32) -> bool {
        use windows_sys::Win32::Foundation::{CloseHandle, WAIT_OBJECT_0};
        use windows_sys::Win32::System::Threading::{CreateEventW, WaitForSingleObject};
        let wide: Vec<u16> = name.encode_utf16().chain(std::iter::once(0)).collect();
        unsafe {
            let event = CreateEventW(std::ptr::null(), 0, 0, wide.as_ptr());
            if event.is_null() {
                return false;
            }
            let result = WaitForSingleObject(event, timeout_ms);
            CloseHandle(event);
            result == WAIT_OBJECT_0
        }
    }

    /// 叫醒正在等的那个实例（事件不存在就自己建一个，无害）。
    pub fn signal_command_event(name: &str) -> bool {
        use windows_sys::Win32::System::Threading::{CreateEventW, SetEvent};
        let wide: Vec<u16> = name.encode_utf16().chain(std::iter::once(0)).collect();
        unsafe {
            let event = CreateEventW(std::ptr::null(), 0, 0, wide.as_ptr());
            if event.is_null() {
                return false;
            }
            SetEvent(event) != 0
        }
    }

    /// 除了自己之外，还有几个同名 exe 在跑。
    pub fn other_instance_count(self_exe_name: &str) -> usize {
        let ours = std::process::id();
        process_ids(self_exe_name)
            .into_iter()
            .filter(|pid| *pid != ours)
            .count()
    }

    /// 关掉 DWM 给这扇窗画的**系统阴影**。
    ///
    /// 悬浮按钮要求「可见部分 = 窗口大小」，可 `WS_POPUP` 窗口默认带一圈
    /// DWM 阴影，看着就像按钮外面套了个灰框（用户截图）。
    pub fn disable_window_shadow(hwnd: isize) {
        if hwnd == 0 {
            return;
        }
        use windows_sys::Win32::Graphics::Dwm::{
            DwmSetWindowAttribute, DWMWA_NCRENDERING_POLICY,
        };
        // DWMNCRP_DISABLED = 1：不画非客户区（阴影随之消失）
        let value: u32 = 1;
        unsafe {
            DwmSetWindowAttribute(
                hwnd as HWND,
                DWMWA_NCRENDERING_POLICY as u32,
                &value as *const u32 as *const _,
                std::mem::size_of::<u32>() as u32,
            );
        }
    }

    /// 弹出系统的「选择文件夹」对话框，返回选中的路径（取消 = None）。
    ///
    /// 用 `SHBrowseForFolderW`：不需要 COM 初始化，也不像 `IFileOpenDialog`
    /// 那样在托盘程序里偶发卡住。
    ///
    /// **必须放到独立线程里开**（和 `pick_ini_file` 它们同一条路）：它自己开
    /// 模态消息循环，直接在主线程点回调里调会把 GPUI 的事件循环卡在模态里、
    /// 重入渲染直接闪退（用户报「点备份目录的选择… 闪退」）。
    pub fn pick_folder_for(title: &str, initial: &str) -> Option<String> {
        let title = title.to_string();
        let initial = initial.to_string();
        in_dialog_thread(move || pick_folder_for_dialog(&title, &initial))
    }

    /// 真正开对话框的那一半（只在独立线程里跑）。
    fn pick_folder_for_dialog(title: &str, initial: &str) -> Option<String> {
        use windows_sys::Win32::System::Com::CoTaskMemFree;
        use windows_sys::Win32::UI::Shell::{
            SHBrowseForFolderW, SHGetPathFromIDListW, BROWSEINFOW,
        };
        let wide = |text: &str| -> Vec<u16> {
            text.encode_utf16().chain(std::iter::once(0)).collect()
        };
        // 初始目录通过回调设置（BFFM_INITIALIZED 时 SendMessage BFFM_SETSELECTION）
        unsafe extern "system" fn callback(
            hwnd: *mut std::ffi::c_void,
            msg: u32,
            _lparam: isize,
            data: isize,
        ) -> i32 {
            use windows_sys::Win32::UI::WindowsAndMessaging::SendMessageW;
            const BFFM_INITIALIZED: u32 = 1;
            const BFFM_SETSELECTIONW: u32 = 0x466;
            if msg == BFFM_INITIALIZED && data != 0 {
                SendMessageW(hwnd as HWND, BFFM_SETSELECTIONW, 1, data);
            }
            0
        }
        unsafe {
            let title_w = wide(title);
            let initial_w = wide(initial);
            let mut info: BROWSEINFOW = std::mem::zeroed();
            info.lpszTitle = title_w.as_ptr();
            info.ulFlags = 0x0000_0040; // BIF_NEWDIALOGSTYLE
            if !initial.is_empty() {
                info.lpfn = Some(callback);
                info.lParam = initial_w.as_ptr() as isize;
            }
            let pidl = SHBrowseForFolderW(&info);
            if pidl.is_null() {
                return None;
            }
            let mut buf = [0u16; 1024];
            let ok = SHGetPathFromIDListW(pidl, buf.as_mut_ptr()) != 0;
            CoTaskMemFree(pidl as *mut _);
            if !ok {
                return None;
            }
            let len = buf.iter().position(|c| *c == 0).unwrap_or(0);
            Some(String::from_utf16_lossy(&buf[..len]))
        }
    }

    /// 给窗口挂上程序图标（任务栏按钮 / Alt+Tab / 窗口左上角都用它）。
    ///
    /// 设置窗口、编辑窗口这些自建窗口没有设过图标：GPUI 建的是普通顶层窗口，
    /// 类图标是空的 —— 任务栏里就是一块白板（用户截图里那种）。
    ///
    /// **exe 本身没有嵌图标资源**（`ExtractIconExW` 拿不到）：直接用托盘那枚
    /// 内置图标（`assets/icon.ico`）现做 HICON 设上去（`WM_SETICON`）：
    /// 大图标按窗口所在屏 DPI 给 32~96，小图标 16。
    pub fn set_window_icon(hwnd: isize) {
        use windows_sys::Win32::UI::WindowsAndMessaging::{
            SendMessageW, ICON_BIG, ICON_SMALL, WM_SETICON,
        };
        if hwnd == 0 {
            return;
        }
        let scale = window_scale(hwnd).unwrap_or(1.0).clamp(1.0, 3.0);
        let big = crate::tray::window_hicon((32.0 * scale).round() as u32);
        let small = crate::tray::window_hicon(16);
        unsafe {
            if big != 0 {
                SendMessageW(hwnd as HWND, WM_SETICON, ICON_BIG as usize, big);
            }
            if small != 0 {
                SendMessageW(hwnd as HWND, WM_SETICON, ICON_SMALL as usize, small);
            }
        }
    }

    /// 用**窗口区域**把四角硬裁掉（无抗锯齿，但保证圆角外不露白）。
    ///
    /// DWM 的圆角只对带系统边框的窗口生效；悬浮按钮是 `WS_POPUP + TOOLWINDOW`，
    /// 有些机器上 DWM 根本不裁，窗口矩形的四个角就是白色的（用户截图）。
    pub fn clip_round_region(hwnd: isize, radius: f32, scale: f32) {
        if hwnd == 0 || scale <= 0.0 {
            return;
        }
        use windows_sys::Win32::Graphics::Gdi::{CreateRoundRectRgn, SetWindowRgn};
        use windows_sys::Win32::Foundation::POINT;
        use windows_sys::Win32::Graphics::Gdi::ClientToScreen;
        use windows_sys::Win32::UI::WindowsAndMessaging::{GetClientRect, GetWindowRect};
        unsafe {
            let handle = hwnd as HWND;
            let mut client = RECT {
                left: 0,
                top: 0,
                right: 0,
                bottom: 0,
            };
            let mut window = RECT {
                left: 0,
                top: 0,
                right: 0,
                bottom: 0,
            };
            GetClientRect(handle, &mut client);
            GetWindowRect(handle, &mut window);
            let w = client.right - client.left;
            let h = client.bottom - client.top;
            if w <= 0 || h <= 0 {
                return;
            }
            // **区域坐标是窗口坐标**：必须加上客户区相对窗口的偏移（那圈阴影/边框），
            // 否则裁出来的圆角矩形会往左上偏一块 —— 左边和下边露直角、右边是圆的
            // （用户截图里那个"左右不对称"）。
            let mut origin = POINT { x: 0, y: 0 };
            ClientToScreen(handle, &mut origin);
            let inset_x = origin.x - window.left;
            let inset_y = origin.y - window.top;
            let r = (radius * scale).round().max(0.0) as i32;
            if r <= 0 {
                return;
            }
            let region = CreateRoundRectRgn(
                inset_x,
                inset_y,
                inset_x + w + 1,
                inset_y + h + 1,
                r * 2,
                r * 2,
            );
            if !region.is_null() {
                SetWindowRgn(handle, region, 1);
            }
        }
    }

    /// 同上，但半径由调用方给（菜单列的圆角跟设置项走）。
    pub fn set_rounded_corners_with(hwnd: isize, scale: f32, radius: f32) {
        if scale <= 0.0 {
            return;
        }
        let handle = hwnd as HWND;

        // Win11（build ≥ 22000）交给 DWM，能拿到抗锯齿的平滑圆角。
        // 注意不能靠 DwmSetWindowAttribute 的返回值判断：Win10 会返回 S_OK 但什么也不做。
        if is_windows_11() {
            // Win11 交给 DWM：**先把可能残留的区域裁剪切掉**。
            // 区域裁剪是硬边（没有抗锯齿），只要它还在，DWM 的平滑圆角就被它盖住，
            // 看到的就是「圆角有锯齿」——这是菜单窗口 resize / 复用时最容易踩的坑。
            unsafe {
                SetWindowRgn(handle, std::ptr::null_mut(), 1);
            }
            native_round_corners(hwnd);
            return;
        }

        // 区域坐标是「窗口坐标」，要加上客户区相对窗口的偏移
        unsafe {
            let mut client = RECT {
                left: 0,
                top: 0,
                right: 0,
                bottom: 0,
            };
            GetClientRect(handle, &mut client);
            let mut window = RECT {
                left: 0,
                top: 0,
                right: 0,
                bottom: 0,
            };
            GetWindowRect(handle, &mut window);
            let mut origin = POINT { x: 0, y: 0 };
            ClientToScreen(handle, &mut origin);
            let inset_x = origin.x - window.left;
            let inset_y = origin.y - window.top;

            let radius = (radius * scale).round().max(0.0) as i32;
            let rgn = CreateRoundRectRgn(
                inset_x,
                inset_y,
                inset_x + client.right + 1,
                inset_y + client.bottom + 1,
                radius * 2,
                radius * 2,
            );
            // SetWindowRgn 会接管这个 region，不需要（也不能）DeleteObject
            SetWindowRgn(handle, rgn, 1);
        }
    }

    /// 窗口客户区尺寸变化后，重新按**当前客户区**裁一次圆角区域。
    ///
    /// Win10 的 `SetWindowRgn` 区域不会跟着窗口缩放：建窗时裁一次、之后再 resize
    /// 就会留在旧尺寸 —— 变小时右边/底部裁不到（露出直角白底），变大时会把内容裁掉。
    /// Win11 由 DWM 自动跟随窗口尺寸，这里跳过。
    /// `radius` 传窗口根元素实际的圆角，避免区域圆角和画出来的圆角大小不一致。
    pub fn refresh_round_region_with(hwnd: isize, scale: f32, radius: f32) {
        if hwnd == 0 || scale <= 0.0 {
            return;
        }
        if is_windows_11() {
            return;
        }
        set_rounded_corners_with(hwnd, scale, radius);
    }

    /// 只改窗口尺寸（按**客户区**算），**绝不激活**。
    ///
    /// 为什么不用 GPUI 的 `window.resize()`：它内部是
    /// `SetWindowPos(hwnd, None, .., SWP_NOMOVE)` —— **漏了 `SWP_NOACTIVATE`**，
    /// 于是每改一次尺寸就把这个窗口抢成前台。悬停提示用它会顺手把菜单的前台抢走，
    /// 菜单的 watchdog 一看「前台不是菜单」就当场把菜单收了（实测：提示一冒出来
    /// 菜单就整片消失）。尺寸变化 GPUI 自己会从 `WM_SIZE` 里知道，不用它代劳。
    pub fn resize_window(hwnd: isize, width: f32, height: f32, scale: f32) {
        if hwnd == 0 {
            return;
        }
        unsafe {
            let hwnd = hwnd as HWND;
            // 客户区 → 窗口矩形要加回那圈非客户区（阴影 + 圆角边框），厚度按当前窗口量
            let mut window = RECT {
                left: 0,
                top: 0,
                right: 0,
                bottom: 0,
            };
            let mut client = RECT {
                left: 0,
                top: 0,
                right: 0,
                bottom: 0,
            };
            GetWindowRect(hwnd, &mut window);
            GetClientRect(hwnd, &mut client);
            let extra_w = (window.right - window.left) - (client.right - client.left);
            let extra_h = (window.bottom - window.top) - (client.bottom - client.top);
            // **向上取整**：`round` 在 175% 这类小数缩放下会少算零点几个逻辑像素，
            // 客户区就比内容矮一丢丢 —— 最后一行文字被裁掉一截（悬停提示在 175%
            // 下「显示不全」就是这么来的）。宁可多一个物理像素，也不能切字。
            let physical_width = (width * scale).ceil() as i32;
            let physical_height = (height * scale).ceil() as i32;
            SetWindowPos(
                hwnd,
                std::ptr::null_mut(),
                0,
                0,
                physical_width + extra_w,
                physical_height + extra_h,
                SWP_NOMOVE | SWP_NOZORDER | SWP_NOACTIVATE,
            )
        };
    }

    /// 把客户区做到**至少** `width × height` 逻辑像素。
    ///
    /// 不靠「按 DPI 换算一次就完事」：175% 这种小数缩放下取整、非客户区的圆角
    /// 阴影、窗口刚建好时的 DPI 切换，每一样都可能让它差几个像素 —— 差的那几个
    /// 像素正好把最后一行文字切掉（悬停提示「文字被裁一半、卡片尺寸不对」）。
    ///
    /// 做法：设一次 → **读回真实客户区** → 不够就按差值再设。最多三轮，收敛就停。

    /// 某个窗口所在显示器的缩放比例（找不到就 None）。
    pub fn scale_factor_of_hwnd(hwnd: isize) -> Option<f32> {
        if hwnd == 0 {
            return None;
        }
        // **先问窗口自己的 Per-Monitor DPI（GetDpiForWindow）**。
        //
        // 以前直接 `GetDC(hwnd) + GetDeviceCaps(LOGPIXELSX)`：那只反映「系统 / 主屏」
        // 的 DPI。主屏 150%、副屏 100% 的机器上，副屏的菜单窗口会被报成 1.5，
        // `sync_with` 的跨屏校正就把 live.scale 从 1.0 改成 1.5 —— 窗口实际按
        // 1.0 摆，client_size/scale 和 width 永远对不上 → resized 恒 true →
        // 每轮 sync 都进 place 的重绘分支 → 重入 update 直接闪退（群友报的
        // 「副屏呼出菜单 / 托盘右键闪退，主屏正常」）。
        if let Some(scale) = window_scale(hwnd) {
            return Some(scale);
        }
        // 老系统没有 GetDpiForWindow 才退回 GDI（主屏口径，聊胜于无）
        use windows_sys::Win32::Graphics::Gdi::{
            GetDC, GetDeviceCaps, ReleaseDC, LOGPIXELSX,
        };
        unsafe {
            let dc = GetDC(hwnd as HWND);
            if dc.is_null() {
                return None;
            }
            let dpi = GetDeviceCaps(dc, LOGPIXELSX as i32);
            ReleaseDC(hwnd as HWND, dc);
            if dpi > 0 {
                Some(dpi as f32 / 96.0)
            } else {
                None
            }
        }
    }

    /// 把它设成工具窗（不进 Alt+Tab / 任务栏），并且不抢焦点。
    pub fn set_tool_window(hwnd: isize, on: bool) {
        if hwnd == 0 {
            return;
        }
        const WS_EX_TOOLWINDOW: isize = 0x0000_0080;
        const WS_EX_NOACTIVATE: isize = 0x0800_0000;
        use windows_sys::Win32::UI::WindowsAndMessaging::{GetWindowLongPtrW, SetWindowLongPtrW, GWL_EXSTYLE};
        unsafe {
            let style = GetWindowLongPtrW(hwnd as HWND, GWL_EXSTYLE);
            let next = if on {
                style | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE
            } else {
                style & !WS_EX_TOOLWINDOW
            };
            SetWindowLongPtrW(hwnd as HWND, GWL_EXSTYLE, next);
        }
    }

    pub fn fit_client_size(hwnd: isize, width: f32, height: f32, scale: f32) {
        if hwnd == 0 {
            return;
        }
        unsafe {
            let hwnd = hwnd as HWND;
            // 客户区 → 窗口矩形要加回那圈非客户区，厚度按当前窗口量
            let mut window = RECT { left: 0, top: 0, right: 0, bottom: 0 };
            let mut client = RECT { left: 0, top: 0, right: 0, bottom: 0 };
            GetWindowRect(hwnd, &mut window);
            GetClientRect(hwnd, &mut client);
            let extra_w = (window.right - window.left) - (client.right - client.left);
            let extra_h = (window.bottom - window.top) - (client.bottom - client.top);

            let mut scale = window_scale(hwnd as isize).unwrap_or(scale).max(0.5);
            for _ in 0..3 {
                let want_w = (width * scale).ceil() as i32;
                let want_h = (height * scale).ceil() as i32;
                SetWindowPos(
                    hwnd,
                    std::ptr::null_mut(),
                    0,
                    0,
                    want_w + extra_w,
                    want_h + extra_h,
                    SWP_NOMOVE | SWP_NOZORDER | SWP_NOACTIVATE,
                );
                let (got_w, got_h) = client_size(hwnd as isize).unwrap_or((0, 0));
                if got_w >= want_w && got_h >= want_h {
                    return;
                }
                // 窗口的 DPI 是摆上去之后才定下来的：重读一次再补
                scale = window_scale(hwnd as isize).unwrap_or(scale).max(0.5);
            }
        }
    }

    /// 同 [`fit_client_size`]，但**只按传入的 `scale`** 算目标物理尺寸，不读窗口自己的
    /// `GetDpiForWindow`。
    ///
    /// 刚刚藏在主屏建出来、又搬到副屏的窗口，`GetDpiForWindow` 仍可能报主屏的比例
    /// （1.5 而副屏是 1.0）：`fit_client_size` 会优先用它，于是客户区按错误比例放大，
    /// 屏幕右边 / 底下就露出一圈白底。光标屏比例我们确切知道（`cursor::anchor` 的
    /// `GetDpiForMonitor`）时走这个。
    pub fn fit_client_size_at(hwnd: isize, width: f32, height: f32, scale: f32) {
        if hwnd == 0 {
            return;
        }
        let scale = scale.max(0.5);
        unsafe {
            let hwnd = hwnd as HWND;
            let mut window = RECT { left: 0, top: 0, right: 0, bottom: 0 };
            let mut client = RECT { left: 0, top: 0, right: 0, bottom: 0 };
            GetWindowRect(hwnd, &mut window);
            GetClientRect(hwnd, &mut client);
            let extra_w = (window.right - window.left) - (client.right - client.left);
            let extra_h = (window.bottom - window.top) - (client.bottom - client.top);
            let want_w = (width * scale).ceil() as i32;
            let want_h = (height * scale).ceil() as i32;
            SetWindowPos(
                hwnd,
                std::ptr::null_mut(),
                0,
                0,
                want_w + extra_w,
                want_h + extra_h,
                SWP_NOMOVE | SWP_NOZORDER | SWP_NOACTIVATE,
            );
        }
    }

    /// 客户区尺寸（物理像素）。判断「窗口是不是真的变成了我们要的高度」用。
    ///
    /// `window.resize()` 只是**请求**，系统那一侧可能因为窗口刚显示、正被
    /// `SetWindowPos` 抢着摆位置等原因把它吞掉。只看自己记的「上次请求的高度」
    /// 就会以为已经改好了，于是菜单卡在旧高度上：内容超出 → 多出一条滚动条和
    /// 底部的「还有更多」箭头。所以要能读回真实值来对账。
    /// 调试/测试用：把系统光标挪到某个窗口的正中间。
    pub fn move_cursor_to_window(hwnd: isize) -> bool {
        let Some((x, y, w, h)) = window_rect(hwnd) else {
            return false;
        };
        let (cx, cy) = (x + w / 2, y + h / 2);
        unsafe { windows_sys::Win32::UI::WindowsAndMessaging::SetCursorPos(cx, cy) != 0 }
    }

    /// 光标是不是落在这扇窗口上（快捷菜单判断「点外面」用）。
    pub fn cursor_over_hwnd(hwnd: isize) -> bool {
        use windows_sys::Win32::Foundation::POINT;
        use windows_sys::Win32::UI::WindowsAndMessaging::{GetCursorPos, WindowFromPoint};
        if hwnd == 0 {
            return false;
        }
        let mut point = POINT { x: 0, y: 0 };
        unsafe {
            GetCursorPos(&mut point);
        }
        // **用系统给的结果，不要自己拿窗口矩形比**。
        //
        // 菜单列是按「实际可见高度」裁过区域的：矩形下方那一截不属于可见部分。
        // 以前这里比的是 `GetWindowRect`，点在裁掉的那截里也算「在菜单上」→
        // 判定成"没点走"，菜单就不关（用户报的「点空白有概率不关」就是它，
        // 概率取决于点在没裁到的那块里还是裁掉的角落里）。
        let under = unsafe { WindowFromPoint(point) } as isize;
        if under == 0 {
            return false;
        }
        // GPUI 的子窗口 / 交换链窗口都算「落在这扇窗上」
        let root = unsafe {
            windows_sys::Win32::UI::WindowsAndMessaging::GetAncestor(
                under as windows_sys::Win32::Foundation::HWND,
                windows_sys::Win32::UI::WindowsAndMessaging::GA_ROOT,
            )
        } as isize;
        root == hwnd || under == hwnd
    }

    /// 客户区左上角在屏幕上的位置（物理像素）。
    ///
    /// 菜单原点 `live.origin` 说的就是这个点；用 `window_rect_exact` 拿到的是
    /// **含阴影/不可见边框**的窗口矩形，差几个像素，拖完窗口再展开子菜单就会错位。
    pub fn client_origin(hwnd: isize) -> Option<(i32, i32)> {
        use windows_sys::Win32::Foundation::POINT;
        use windows_sys::Win32::Graphics::Gdi::ClientToScreen;
        if hwnd == 0 {
            return None;
        }
        let mut point = POINT { x: 0, y: 0 };
        unsafe {
            if ClientToScreen(hwnd as HWND, &mut point) == 0 {
                return None;
            }
        }
        Some((point.x, point.y))
    }

    pub fn client_size(hwnd: isize) -> Option<(i32, i32)> {
        if hwnd == 0 {
            return None;
        }
        unsafe {
            let mut rect = RECT {
                left: 0,
                top: 0,
                right: 0,
                bottom: 0,
            };
            if GetClientRect(hwnd as HWND, &mut rect) == 0 {
                return None;
            }
            Some((rect.right - rect.left, rect.bottom - rect.top))
        }
    }

    /// 窗口矩形（物理像素：左/上/右/下）。调试定位用。
    /// 把窗口**原地钉回**到给定的屏幕矩形（物理像素，`window_rect` 那套口径）。
    ///
    /// 用于 `activate_window()` 之后：GPUI 会按它记着的原点再摆一次窗
    /// （我们这套是池化 + 手动移动，它记的经常是 0,0），菜单就跳到左上角。
    /// 激活完立刻钉回来，用户看不到跳。
    /// 只挪位置，**绝不改尺寸**（`SWP_NOSIZE`）。
    ///
    /// 悬浮按钮拖动时必须用这个：以前拿 `window_rect` 读到的外框尺寸再设回去，
    /// 每帧都会「外框 = 客户区 + 边框」地放大一圈，拖几下窗口就变得非常大。
    pub fn move_window_only(hwnd: isize, x: i32, y: i32) {
        use windows_sys::Win32::UI::WindowsAndMessaging::{
            SetWindowPos, SWP_NOACTIVATE, SWP_NOSIZE, SWP_NOZORDER,
        };
        if hwnd == 0 {
            return;
        }
        unsafe {
            SetWindowPos(
                hwnd as HWND,
                std::ptr::null_mut(),
                x,
                y,
                0,
                0,
                SWP_NOACTIVATE | SWP_NOZORDER | SWP_NOSIZE,
            )
        };
    }

    pub fn move_window_to(hwnd: isize, rect: (i32, i32, i32, i32)) {
        use windows_sys::Win32::UI::WindowsAndMessaging::{
            SetWindowPos, SWP_NOACTIVATE, SWP_NOZORDER,
        };
        if hwnd == 0 {
            return;
        }
        let (left, top, width, height) = rect;
        unsafe {
            SetWindowPos(
                hwnd as HWND,
                std::ptr::null_mut(),
                left,
                top,
                width,
                height,
                SWP_NOACTIVATE | SWP_NOZORDER,
            )
        };
    }

    pub fn window_rect(hwnd: isize) -> Option<(i32, i32, i32, i32)> {
        if hwnd == 0 {
            return None;
        }
        unsafe {
            let mut rect = RECT {
                left: 0,
                top: 0,
                right: 0,
                bottom: 0,
            };
            if GetWindowRect(hwnd as HWND, &mut rect) == 0 {
                return None;
            }
            Some((rect.left, rect.top, rect.right, rect.bottom))
        }
    }

    /// 光标所在显示器的「工作区」相对整块屏幕的四边内缩（物理像素：左/上/右/下）。
    ///
    /// 任务栏占掉的那一条就在里边（实测本机底部 40px）。菜单如果按整块屏幕夹高度，
    /// 底部 8px 的位置正好藏在任务栏后面，三角箭头就看不见了。
    pub fn work_area_insets() -> Option<(f32, f32, f32, f32)> {
        unsafe {
            let mut cursor = POINT { x: 0, y: 0 };
            if GetCursorPos(&mut cursor) == 0 {
                return None;
            }
            let monitor = MonitorFromPoint(cursor, MONITOR_DEFAULTTONEAREST);
            if monitor.is_null() {
                return None;
            }
            let mut info: MONITORINFO = std::mem::zeroed();
            info.cbSize = std::mem::size_of::<MONITORINFO>() as u32;
            if GetMonitorInfoW(monitor, &mut info) == 0 {
                return None;
            }
            let (monitor_rect, work) = (info.rcMonitor, info.rcWork);
            Some((
                (work.left - monitor_rect.left) as f32,
                (work.top - monitor_rect.top) as f32,
                (monitor_rect.right - work.right) as f32,
                (monitor_rect.bottom - work.bottom) as f32,
            ))
        }
    }

    /// 让 Windows 自己接管一次「拖动窗口 / 拖边框」。
    ///
    /// 做法就是老式窗口常干的那招：`ReleaseCapture` + 告诉系统「按在标题栏上了」，
    /// 之后移动、贴边吸附（Aero Snap）、边框缩放全由系统做，比自己在
    /// `SetWindowPos` 里手搓稳得多。
    ///
    /// ## 为什么是 `PostMessage` 而不是 `SendMessage`
    ///
    /// 这里以前是 `SendMessage(WM_NCLBUTTONDOWN)`。那个调用是**同步**的：
    /// 系统会在本次消息处理内部直接进「拖动模态循环」，而这时候我们正站在
    /// GPUI 的事件回调里 —— `App` 那个 `RefCell` 还借着。
    ///
    /// 模态循环会给本窗口送 `WM_GPUI_TASK_DISPATCHED_ON_MAIN_THREAD`
    /// （`SendMessageTimeout` → wndproc → `run_foreground_task`），GPUI 借机
    /// 把我们的异步任务（菜单的焦点看门狗、悬停提示的延时器）跑一遍；
    /// 那些任务里 `cx.update(...)` 要再 `borrow_mut` 一次 —— 于是
    /// **`RefCell already borrowed` → panic → abort**（0xc0000409，WER 里是 BEX64）。
    /// 表现就是「菜单开着的时候拖一下设置窗口，程序直接没了」。
    ///
    /// 改成 `PostMessage` 后，模态循环由消息泵在**顶层**开始，那时候没有任何借用；
    /// 循环期间被顺带跑掉的异步任务也能正常拿到 `App`。
    /// `SC_MOUSEMOVE` 表示「跟着鼠标走」，不需要真的按住键。
    ///
    /// `area` 现在只用来区分「移动」和「拖边框缩放」（`HT_CAPTION` 之外都当缩放）。
    pub fn start_system_drag(hwnd: isize, area: i32) {
        const WM_SYSCOMMAND: u32 = 0x0112;
        const SC_MOVE: usize = 0xF010;
        const SC_SIZE: usize = 0xF000;
        const SC_MOUSEMOVE: usize = 0x0002;
        let command = if area == super::HT_CAPTION {
            SC_MOVE
        } else {
            SC_SIZE
        };
        unsafe {
            ReleaseCapture();
            PostMessageW(
                hwnd as HWND,
                WM_SYSCOMMAND,
                command | SC_MOUSEMOVE,
                0,
            );
        }
    }

    /// 还原（只清掉「最大化」状态；尺寸由 Windows 自己还回去）。
    ///
    /// 必须用 `ShowWindowAsync`：`ShowWindow` 会把 `WM_SIZE` **同步**送达，
    /// 而我们此刻正在窗口过程里处理点击，gpui 那边的窗口还被借用着，
    /// 尺寸变更回调会被静默丢掉 —— 结果就是窗口小了、界面还按最大化时的尺寸排版。
    /// 异步版本把消息排进队列，等 gpui 处理完手上这帧再回来重排。
    pub fn restore_window(hwnd: isize) {
        unsafe {
            ShowWindowAsync(hwnd as HWND, SW_RESTORE);
        }
    }

    pub fn is_maximized(hwnd: isize) -> bool {
        unsafe { IsZoomed(hwnd as HWND) != 0 }
    }

    /// 当前前台窗口（关菜单时要还焦点给它）。
    pub fn foreground_window() -> isize {
        unsafe { GetForegroundWindow() as isize }
    }

    /// 本机 ANSI 代码页（国内就是 GBK）解成 UTF-8。
    ///
    /// 只给「读别人的文本文件」用：导入 `RunAny.ini` 时那份文件可能是 UTF-8，
    /// 也可能是 ANSI，先按 UTF-8 试，失败了再走这里。解不出来返回 `None`。
    pub fn decode_ansi(bytes: &[u8]) -> Option<String> {
        use windows_sys::Win32::Globalization::{MultiByteToWideChar, CP_ACP};
        if bytes.is_empty() {
            return Some(String::new());
        }
        unsafe {
            let len = MultiByteToWideChar(CP_ACP, 0, bytes.as_ptr(), bytes.len() as i32, std::ptr::null_mut(), 0);
            if len <= 0 {
                return None;
            }
            let mut wide = vec![0u16; len as usize];
            let written =
                MultiByteToWideChar(CP_ACP, 0, bytes.as_ptr(), bytes.len() as i32, wide.as_mut_ptr(), len);
            if written <= 0 {
                return None;
            }
            Some(String::from_utf16_lossy(&wide[..written as usize]))
        }
    }

    /// 最近一个「属于别人」的前台窗口（后台线程每 150ms 更新一次）。
    static RECENT_FOREGROUND: std::sync::atomic::AtomicIsize =
        std::sync::atomic::AtomicIsize::new(0);

    /// 抓选中内容之前先把前台「还给别人」。
    ///
    /// 场景：置顶菜单 + 「不抢焦点」关闭 —— 点菜单项时前台就是我们自己的菜单窗口，
    /// 这时候发 Ctrl+C 等于往自己家窗口发，什么都抓不到（用户实测）。
    /// 这里把前台交回「最近一个别人家的前台窗口」，并等它真的拿到前台。
    pub fn release_foreground_for_capture() {
        let fg = foreground_window();
        if fg == 0 || window_process_id(fg) != std::process::id() {
            return;
        }
        let recent = RECENT_FOREGROUND.load(std::sync::atomic::Ordering::Relaxed);
        if recent == 0 || window_is_self(recent) || is_desktop_window(recent) || !window_alive(recent) {
            return;
        }
        set_foreground(recent);
        let _ = wait_foreground(recent, 200);
    }

    /// 最近一个「属于别人」的前台窗口（悬浮按钮点开菜单时用它收复制键：
    /// 光标停在按钮上，`selection_target()` 会返回我们自己的窗口）。
    pub fn last_foreign_foreground() -> isize {
        RECENT_FOREGROUND.load(std::sync::atomic::Ordering::Relaxed)
    }

    /// 窗口标题（打日志用；拿不到就是空串）。
    /// 这个窗口是不是「桌面」（Progman / WorkerW / 任务栏 SHELLDLL_DefView 这类）。
    ///
    /// 桌面上不可能有选中内容，抓取整条链路（等修饰键 → 发 Ctrl+C → 等剪贴板）
    /// 纯浪费时间 —— 按快捷键时如果前台就是桌面，直接跳过，菜单立刻出来。
    pub fn is_desktop_window(hwnd: isize) -> bool {
        if hwnd == 0 {
            return false;
        }
        let mut buf = [0u16; 128];
        let len = unsafe { GetClassNameW(hwnd as HWND, buf.as_mut_ptr(), buf.len() as i32) };
        if len <= 0 {
            return false;
        }
        matches!(
            String::from_utf16_lossy(&buf[..len as usize]).as_str(),
            "Progman" | "WorkerW" | "SHELLDLL_DefView" | "SysListView32"
        )
    }

    #[allow(dead_code)]
    pub fn window_title(hwnd: isize) -> String {
        if hwnd == 0 {
            return String::new();
        }
        unsafe {
            let hwnd = hwnd as HWND;
            let len = GetWindowTextLengthW(hwnd);
            if len <= 0 {
                return String::new();
            }
            let mut buffer = vec![0u16; len as usize + 1];
            let n = GetWindowTextW(hwnd, buffer.as_mut_ptr(), buffer.len() as i32);
            String::from_utf16_lossy(&buffer[..n.max(0) as usize])
        }
    }

    /// 抓取选中内容该对着谁发复制键。
    ///
    /// 平常就是前台窗口。但前台经常是**我们自己的**窗口（用户刚在设置页里
    /// 配好快捷键就按下试一下，或者菜单刚收起来焦点还没回去）——
    /// 这时候要用「用户刚才待着的那个窗口」。找它的顺序：
    ///
    /// 1. 后台每 150ms 记一次的「最近一个**属于别人**的前台窗口」（`watch_foreground`），
    ///    这个最准：用户点我们的窗口之前，焦点确实在那儿；
    /// 2. 记的那个已经关掉了 → 沿 z 序往下找第一个别人的顶层窗口。
    ///    这只是兜底：z 序里有悬浮球、桌宠、任务栏工具这些常驻窗口，
    ///    它们常常压在你真正要用的窗口上面。
    ///
    /// 返回 `0` 表示「真的没地方可抓」。
    // 现在没有调用方了（前台是自己人时改成「干脆不抓」，见 `selection::capture`），
    // 留着是因为「从下面那个窗口抓」这件事本身还是有用的，别的地方可能再捡起来。
    #[allow(dead_code)]
    pub fn capture_target() -> isize {
        let ours = std::process::id();
        let foreground = foreground_window();
        if foreign_window(foreground, ours) {
            return foreground;
        }
        let remembered = last_foreign_foreground();
        if remembered != 0 && foreign_window(remembered, ours) {
            return remembered;
        }
        // 兜底：从 z 序最上面开始往下走
        let mut hwnd = unsafe { GetTopWindow(std::ptr::null_mut()) };
        let mut guard = 0;
        while !hwnd.is_null() && guard < 400 {
            if foreign_window(hwnd as isize, ours) {
                return hwnd as isize;
            }
            hwnd = unsafe { GetWindow(hwnd, GW_HWNDNEXT) };
            guard += 1;
        }
        0
    }

    /// 后台记「最近一个属于别人的前台窗口」，给 [`capture_target`] 用。
    ///
    /// 起一个每 150ms 采一次的线程（一个 `GetForegroundWindow` + 一个
    /// `GetWindowThreadProcessId`，几乎不占 CPU）。比沿 z 序猜可靠得多。
    pub fn watch_foreground() {
        use std::sync::atomic::Ordering;
        std::thread::spawn(|| loop {
            let hwnd = foreground_window();
            if hwnd != 0 && window_process_id(hwnd) != std::process::id() {
                RECENT_FOREGROUND.store(hwnd, Ordering::Relaxed);
            }
            std::thread::sleep(std::time::Duration::from_millis(150));
        });
    }

    /// 这个窗口属于**别人**、并且值得往里发 Ctrl+C 吗。
    fn foreign_window(hwnd: isize, ours: u32) -> bool {
        if hwnd == 0 || window_process_id(hwnd) == ours {
            return false;
        }
        unsafe {
            let hwnd = hwnd as HWND;
            if IsWindowVisible(hwnd) == 0 {
                return false;
            }
            // 桌面 / 任务栏 / 输入法候选框之类：没有标题的顶层窗口一般都不是编辑器
            if GetWindowTextLengthW(hwnd) == 0 {
                return false;
            }
            // 只要顶层窗口（子窗口发复制键没意义）
            GetWindow(hwnd, GW_OWNER).is_null() || GetAncestor(hwnd, GA_ROOT) == hwnd
        }
    }

    /// 等焦点落到 `hwnd` 上（最多 `max_ms`），返回是否等到了。
    pub fn wait_foreground(hwnd: isize, max_ms: u64) -> bool {
        if hwnd == 0 {
            return false;
        }
        let deadline = std::time::Instant::now() + std::time::Duration::from_millis(max_ms);
        loop {
            if foreground_window() == hwnd {
                return true;
            }
            if std::time::Instant::now() >= deadline {
                return false;
            }
            std::thread::sleep(std::time::Duration::from_millis(12));
        }
    }

    /// 在**另一个线程**上跑一个文件对话框，等它返回。
    ///
    /// 为什么非得换线程：`GetOpenFileNameW` 会自己开一个模态消息循环，而它会
    /// 顺手把我们自己窗口的 Windows 消息也抽出来派发 —— 可这会儿调用方正握着
    /// `&mut App`（它是在点击回调里被调用的），GPUI 再想借用一次 `App` 就是
    /// 「already borrowed」panic，表现就是**点「选文件」偶尔闪退**。
    ///
    /// 换到独立线程之后，主线程只是阻塞等待（界面短暂不重绘，和普通模态框一样），
    /// 对话框的消息循环跑在自己的线程里，两边互不干扰。
    fn in_dialog_thread(run: impl FnOnce() -> Option<String> + Send + 'static) -> Option<String> {
        std::thread::Builder::new()
            .name("runany-dialog".into())
            .spawn(move || {
                // Win10 的系统文件夹对话框（BIF_NEWDIALOGSTYLE）/ 文件对话框
                // 依赖当前线程的 COM STA：不初始化在部分机器上会直接失败或卡死。
                use windows_sys::Win32::System::Com::{
                    CoInitializeEx, CoUninitialize, COINIT_APARTMENTTHREADED,
                    COINIT_DISABLE_OLE1DDE,
                };
                let hr = unsafe {
                    CoInitializeEx(
                        std::ptr::null_mut(),
                        (COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE) as u32,
                    )
                };
                let out = run();
                if hr >= 0 {
                    unsafe { CoUninitialize() };
                }
                out
            })
            .ok()?
            .join()
            .ok()
            .flatten()
    }

    /// 弹出系统的「打开文件」对话框，选一张图当菜单图标。
    ///
    /// 用 `GetOpenFileNameW`（comdlg32）而不是自己拉一个文件浏览器：
    /// 它会自己开模态消息循环，选完才返回，省得写一整个对话框。
    /// 过滤器只留图片，避免用户选到别的东西。
    pub fn pick_image_file() -> Option<String> {
        in_dialog_thread(pick_image_file_dialog)
    }

    /// 真正开对话框的那一半（只在独立线程里跑）。
    fn pick_image_file_dialog() -> Option<String> {
        use windows_sys::Win32::UI::Controls::Dialogs::{
            GetOpenFileNameW, OFN_EXPLORER, OFN_FILEMUSTEXIST, OFN_HIDEREADONLY, OFN_NOCHANGEDIR,
            OFN_PATHMUSTEXIST,
            OPENFILENAMEW,
        };

        // 文件对话框的过滤器是 Windows 原生控件，在系统对话框里，只能按语言各写一份
        let filter: Vec<u16> = if crate::i18n::is_english() {
            "Images (*.svg;*.ico;*.png;*.bmp;*.jpg;*.webp)\0*.svg;*.ico;*.png;*.bmp;*.jpg;*.jpeg;*.webp\0All files (*.*)\0*.*\0\0"
        } else {
            "图片 (*.svg;*.ico;*.png;*.bmp;*.jpg;*.webp)\0*.svg;*.ico;*.png;*.bmp;*.jpg;*.jpeg;*.webp\0所有文件 (*.*)\0*.*\0\0"
        }
        .encode_utf16()
        .collect();
        let mut buffer = [0u16; 1024];
        let mut dialog: OPENFILENAMEW = unsafe { std::mem::zeroed() };
        dialog.lStructSize = std::mem::size_of::<OPENFILENAMEW>() as u32;
        dialog.lpstrFilter = filter.as_ptr();
        dialog.lpstrFile = buffer.as_mut_ptr();
        dialog.nMaxFile = buffer.len() as u32;
        dialog.Flags = OFN_EXPLORER | OFN_FILEMUSTEXIST | OFN_PATHMUSTEXIST | OFN_HIDEREADONLY
            // 不勾这个：对话框会把进程的当前目录改到用户选的那个文件夹去，
            // 之后所有相对路径（图标、脚本）就全跟着跑偏
            | OFN_NOCHANGEDIR;
        let opened = unsafe { GetOpenFileNameW(&mut dialog) };
        if opened == 0 {
            return None; // 用户取消
        }
        let len = buffer.iter().position(|&unit| unit == 0).unwrap_or(0);
        (len > 0).then(|| String::from_utf16_lossy(&buffer[..len]))
    }

    /// 弹「打开文件」对话框，选一份 RunAny 原版的菜单配置（`RunAny.ini`）。
    pub fn pick_ini_file() -> Option<String> {
        in_dialog_thread(pick_ini_file_dialog)
    }

    /// 真正开对话框的那一半（只在独立线程里跑）。
    fn pick_ini_file_dialog() -> Option<String> {
        use windows_sys::Win32::UI::Controls::Dialogs::{
            GetOpenFileNameW, OFN_EXPLORER, OFN_FILEMUSTEXIST, OFN_HIDEREADONLY, OFN_NOCHANGEDIR,
            OFN_PATHMUSTEXIST,
            OPENFILENAMEW,
        };

        let filter: Vec<u16> = if crate::i18n::is_english() {
            "RunAny menu (*.ini)\0*.ini\0All files (*.*)\0*.*\0\0"
        } else {
            "RunAny 菜单配置 (*.ini)\0*.ini\0所有文件 (*.*)\0*.*\0\0"
        }
        .encode_utf16()
        .collect();
        let mut buffer = [0u16; 1024];
        let mut dialog: OPENFILENAMEW = unsafe { std::mem::zeroed() };
        dialog.lStructSize = std::mem::size_of::<OPENFILENAMEW>() as u32;
        dialog.lpstrFilter = filter.as_ptr();
        dialog.lpstrFile = buffer.as_mut_ptr();
        dialog.nMaxFile = buffer.len() as u32;
        dialog.Flags = OFN_EXPLORER | OFN_FILEMUSTEXIST | OFN_PATHMUSTEXIST | OFN_HIDEREADONLY
            // 不勾这个：对话框会把进程的当前目录改到用户选的那个文件夹去，
            // 之后所有相对路径（图标、脚本）就全跟着跑偏
            | OFN_NOCHANGEDIR;
        let opened = unsafe { GetOpenFileNameW(&mut dialog) };
        if opened == 0 {
            return None;
        }
        let len = buffer.iter().position(|&unit| unit == 0).unwrap_or(0);
        (len > 0).then(|| String::from_utf16_lossy(&buffer[..len]))
    }

    /// 弹「打开文件」对话框，选一个 AutoHotkey 脚本（`.ahk`）。
    pub fn pick_script_file() -> Option<String> {
        in_dialog_thread(pick_script_file_dialog)
    }

    /// 真正开对话框的那一半（只在独立线程里跑）。
    fn pick_script_file_dialog() -> Option<String> {
        use windows_sys::Win32::UI::Controls::Dialogs::{
            GetOpenFileNameW, OFN_EXPLORER, OFN_FILEMUSTEXIST, OFN_HIDEREADONLY, OFN_NOCHANGEDIR,
            OFN_PATHMUSTEXIST,
            OPENFILENAMEW,
        };

        let filter: Vec<u16> = if crate::i18n::is_english() {
            "AutoHotkey script (*.ahk)\0*.ahk\0All files (*.*)\0*.*\0\0"
        } else {
            "AutoHotkey 脚本 (*.ahk)\0*.ahk\0所有文件 (*.*)\0*.*\0\0"
        }
        .encode_utf16()
        .collect();
        let mut buffer = [0u16; 1024];
        let mut dialog: OPENFILENAMEW = unsafe { std::mem::zeroed() };
        dialog.lStructSize = std::mem::size_of::<OPENFILENAMEW>() as u32;
        dialog.lpstrFilter = filter.as_ptr();
        dialog.lpstrFile = buffer.as_mut_ptr();
        dialog.nMaxFile = buffer.len() as u32;
        dialog.Flags = OFN_EXPLORER | OFN_FILEMUSTEXIST | OFN_PATHMUSTEXIST | OFN_HIDEREADONLY
            // 不勾这个：对话框会把进程的当前目录改到用户选的那个文件夹去，
            // 之后所有相对路径（图标、脚本）就全跟着跑偏
            | OFN_NOCHANGEDIR;
        let opened = unsafe { GetOpenFileNameW(&mut dialog) };
        if opened == 0 {
            return None;
        }
        let len = buffer.iter().position(|&unit| unit == 0).unwrap_or(0);
        (len > 0).then(|| String::from_utf16_lossy(&buffer[..len]))
    }

    /// 弹「选任意文件」对话框（扩展的 path 类型选项用）。
    pub fn pick_any_file(title: &str) -> Option<String> {
        let title = title.to_string();
        in_dialog_thread(move || pick_any_file_dialog(&title))
    }

    fn pick_any_file_dialog(title: &str) -> Option<String> {
        use windows_sys::Win32::UI::Controls::Dialogs::{
            GetOpenFileNameW, OFN_EXPLORER, OFN_FILEMUSTEXIST, OFN_HIDEREADONLY, OFN_NOCHANGEDIR,
            OFN_PATHMUSTEXIST, OPENFILENAMEW,
        };
        let filter: Vec<u16> = "所有文件 (*.*)\0*.*\0\0".encode_utf16().collect();
        let title: Vec<u16> = title.encode_utf16().chain(std::iter::once(0)).collect();
        let mut buffer = [0u16; 1024];
        let mut dialog: OPENFILENAMEW = unsafe { std::mem::zeroed() };
        dialog.lStructSize = std::mem::size_of::<OPENFILENAMEW>() as u32;
        dialog.lpstrFilter = filter.as_ptr();
        dialog.lpstrFile = buffer.as_mut_ptr();
        dialog.nMaxFile = buffer.len() as u32;
        dialog.lpstrTitle = title.as_ptr();
        dialog.Flags = OFN_EXPLORER | OFN_FILEMUSTEXIST | OFN_PATHMUSTEXIST | OFN_HIDEREADONLY
            | OFN_NOCHANGEDIR;
        let opened = unsafe { GetOpenFileNameW(&mut dialog) };
        if opened == 0 {
            return None;
        }
        let len = buffer.iter().position(|&unit| unit == 0).unwrap_or(0);
        (len > 0).then(|| String::from_utf16_lossy(&buffer[..len]))
    }

    /// 从注册表 `App Paths\<exe>` 找程序的安装路径（HKCU 优先，再 HKLM）。
    pub fn app_path_from_registry(exe: &str) -> Option<String> {
        use windows_sys::Win32::System::Registry::{
            RegGetValueW, HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, RRF_RT_REG_SZ,
        };
        if exe.trim().is_empty() {
            return None;
        }
        let key: Vec<u16> = format!(
            "SOFTWARE\\Microsoft\\Windows\\CurrentVersion\\App Paths\\{}",
            exe.trim()
        )
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect();
        let value: Vec<u16> = "\0".encode_utf16().collect();
        for root in [HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE] {
            let mut buffer = vec![0u16; 1024];
            let mut size = (buffer.len() * 2) as u32;
            let status = unsafe {
                RegGetValueW(
                    root,
                    key.as_ptr(),
                    value.as_ptr(),
                    RRF_RT_REG_SZ,
                    std::ptr::null_mut(),
                    buffer.as_mut_ptr().cast(),
                    &mut size,
                )
            };
            if status == 0 {
                let text = String::from_utf16_lossy(&buffer);
                let text = text.trim_end_matches('\0').trim();
                let path = if let Some(rest) = text.strip_prefix('"') {
                    rest.split('"').next().unwrap_or("").to_string()
                } else {
                    text.to_string()
                };
                if !path.is_empty() && std::path::Path::new(&path).is_file() {
                    return Some(path);
                }
            }
        }
        None
    }

    /// 弹「选择 zip 文件」对话框（导入扩展包用）。
    pub fn pick_zip_file() -> Option<String> {
        in_dialog_thread(pick_zip_file_dialog)
    }

    fn pick_zip_file_dialog() -> Option<String> {
        use windows_sys::Win32::UI::Controls::Dialogs::{
            GetOpenFileNameW, OFN_EXPLORER, OFN_FILEMUSTEXIST, OFN_HIDEREADONLY, OFN_NOCHANGEDIR,
            OFN_PATHMUSTEXIST, OPENFILENAMEW,
        };

        let filter: Vec<u16> = if crate::i18n::is_english() {
            "Extension package (*.runaext;*.zip)\0*.runaext;*.zip\0All files (*.*)\0*.*\0\0"
        } else {
            "扩展包 (*.runaext;*.zip)\0*.runaext;*.zip\0所有文件 (*.*)\0*.*\0\0"
        }
        .encode_utf16()
        .collect();
        let mut buffer = [0u16; 1024];
        let mut dialog: OPENFILENAMEW = unsafe { std::mem::zeroed() };
        dialog.lStructSize = std::mem::size_of::<OPENFILENAMEW>() as u32;
        dialog.lpstrFilter = filter.as_ptr();
        dialog.lpstrFile = buffer.as_mut_ptr();
        dialog.nMaxFile = buffer.len() as u32;
        dialog.Flags = OFN_EXPLORER | OFN_FILEMUSTEXIST | OFN_PATHMUSTEXIST | OFN_HIDEREADONLY
            | OFN_NOCHANGEDIR;
        let opened = unsafe { GetOpenFileNameW(&mut dialog) };
        if opened == 0 {
            return None;
        }
        let len = buffer.iter().position(|&unit| unit == 0).unwrap_or(0);
        (len > 0).then(|| String::from_utf16_lossy(&buffer[..len]))
    }

    /// 弹「选择文件夹」对话框（导入原版插件目录用）。
    pub fn pick_folder() -> Option<String> {
        in_dialog_thread(pick_folder_dialog)
    }

    fn pick_folder_dialog() -> Option<String> {
        use windows_sys::Win32::UI::Shell::{
            SHBrowseForFolderW, SHGetPathFromIDListW, BIF_NEWDIALOGSTYLE, BIF_RETURNONLYFSDIRS,
            BROWSEINFOW,
        };
        let title: Vec<u16> = crate::i18n::t("选原版 RunAny 的 RunPlugins 目录")
            .encode_utf16()
            .chain(std::iter::once(0))
            .collect();
        let mut display = [0u16; 512];
        let info = BROWSEINFOW {
            hwndOwner: std::ptr::null_mut(),
            pidlRoot: std::ptr::null_mut(),
            pszDisplayName: display.as_mut_ptr(),
            lpszTitle: title.as_ptr(),
            ulFlags: BIF_RETURNONLYFSDIRS | BIF_NEWDIALOGSTYLE,
            lpfn: None,
            lParam: 0,
            iImage: 0,
        };
        unsafe {
            let pidl = SHBrowseForFolderW(&info);
            if pidl.is_null() {
                return None;
            }
            let mut buffer = [0u16; 1024];
            let ok = SHGetPathFromIDListW(pidl, buffer.as_mut_ptr()) != 0;
            // 释放 SHBrowseForFolder 给的 pidl
            {
                use windows_sys::Win32::System::Com::CoTaskMemFree;
                CoTaskMemFree(pidl as *const core::ffi::c_void);
            }
            if !ok {
                return None;
            }
            let len = buffer.iter().position(|&unit| unit == 0).unwrap_or(0);
            (len > 0).then(|| String::from_utf16_lossy(&buffer[..len]))
        }
    }

    /// 弹「打开文件」对话框，选一个可执行文件（程序搜索页手动指定路径用）。
    pub fn pick_program_file() -> Option<String> {
        in_dialog_thread(pick_program_file_dialog)
    }

    /// 真正开对话框的那一半（只在独立线程里跑）。
    fn pick_program_file_dialog() -> Option<String> {
        use windows_sys::Win32::UI::Controls::Dialogs::{
            GetOpenFileNameW, OFN_EXPLORER, OFN_FILEMUSTEXIST, OFN_HIDEREADONLY, OFN_NOCHANGEDIR,
            OFN_PATHMUSTEXIST,
            OPENFILENAMEW,
        };

        let filter: Vec<u16> = if crate::i18n::is_english() {
            "Programs (*.exe;*.bat;*.cmd;*.com)\0*.exe;*.bat;*.cmd;*.com\0All files (*.*)\0*.*\0\0"
        } else {
            "程序 (*.exe;*.bat;*.cmd;*.com)\0*.exe;*.bat;*.cmd;*.com\0所有文件 (*.*)\0*.*\0\0"
        }
        .encode_utf16()
        .collect();
        let mut buffer = [0u16; 1024];
        let mut dialog: OPENFILENAMEW = unsafe { std::mem::zeroed() };
        dialog.lStructSize = std::mem::size_of::<OPENFILENAMEW>() as u32;
        dialog.lpstrFilter = filter.as_ptr();
        dialog.lpstrFile = buffer.as_mut_ptr();
        dialog.nMaxFile = buffer.len() as u32;
        dialog.Flags = OFN_EXPLORER | OFN_FILEMUSTEXIST | OFN_PATHMUSTEXIST | OFN_HIDEREADONLY
            // 不勾这个：对话框会把进程的当前目录改到用户选的那个文件夹去，
            // 之后所有相对路径（图标、脚本）就全跟着跑偏
            | OFN_NOCHANGEDIR;
        let opened = unsafe { GetOpenFileNameW(&mut dialog) };
        if opened == 0 {
            return None;
        }
        let len = buffer.iter().position(|&unit| unit == 0).unwrap_or(0);
        (len > 0).then(|| String::from_utf16_lossy(&buffer[..len]))
    }

    /// 把某个窗口拉到前台（切回用户原来那个应用）。
    pub fn set_foreground(hwnd: isize) {
        if hwnd != 0 {
            unsafe {
                SetForegroundWindow(hwnd as HWND);
            }
        }
    }

    /// 调试/测试用：把**整个虚拟屏幕**截一张 PNG（我自己核对界面用）。
    pub fn capture_screen(path: &str) -> bool {
        use windows_sys::Win32::Graphics::Gdi::{
            BitBlt, CreateCompatibleBitmap, CreateCompatibleDC, DeleteDC, DeleteObject, GetDC,
            GetDIBits, ReleaseDC, SelectObject, BITMAPINFO, BITMAPINFOHEADER, DIB_RGB_COLORS,
            SRCCOPY,
        };
        use windows_sys::Win32::UI::WindowsAndMessaging::{
            GetSystemMetrics, SM_CXVIRTUALSCREEN, SM_CYVIRTUALSCREEN, SM_XVIRTUALSCREEN,
            SM_YVIRTUALSCREEN,
        };
        unsafe {
            let (x, y) = (
                GetSystemMetrics(SM_XVIRTUALSCREEN),
                GetSystemMetrics(SM_YVIRTUALSCREEN),
            );
            let (w, h) = (
                GetSystemMetrics(SM_CXVIRTUALSCREEN),
                GetSystemMetrics(SM_CYVIRTUALSCREEN),
            );
            if w <= 0 || h <= 0 {
                return false;
            }
            let screen = GetDC(std::ptr::null_mut());
            let mem = CreateCompatibleDC(screen);
            let bmp = CreateCompatibleBitmap(screen, w, h);
            let old = SelectObject(mem, bmp as _);
            BitBlt(mem, 0, 0, w, h, screen, x, y, SRCCOPY);
            let mut info: BITMAPINFO = std::mem::zeroed();
            info.bmiHeader.biSize = std::mem::size_of::<BITMAPINFOHEADER>() as u32;
            info.bmiHeader.biWidth = w;
            info.bmiHeader.biHeight = -h; // 负数 = 自顶向下
            info.bmiHeader.biPlanes = 1;
            info.bmiHeader.biBitCount = 32;
            info.bmiHeader.biCompression = 0; // BI_RGB
            let mut buf = vec![0u8; (w * h * 4) as usize];
            let got = GetDIBits(
                mem,
                bmp,
                0,
                h as u32,
                buf.as_mut_ptr() as *mut _,
                &mut info,
                DIB_RGB_COLORS,
            );
            SelectObject(mem, old);
            DeleteObject(bmp as _);
            DeleteDC(mem);
            ReleaseDC(std::ptr::null_mut(), screen);
            if got == 0 {
                return false;
            }
            // GDI 给的是 BGRA
            for px in buf.chunks_exact_mut(4) {
                px.swap(0, 2);
                px[3] = 255;
            }
            let Some(img) = image::RgbaImage::from_raw(w as u32, h as u32, buf) else {
                return false;
            };
            img.save(path).is_ok()
        }
    }

    /// 调试/测试用：给某个窗口发一次右键点击（模拟用户点它）。
    pub fn send_right_click(hwnd: isize) -> bool {
        use windows_sys::Win32::UI::WindowsAndMessaging::{
            PostMessageW, WM_RBUTTONDOWN, WM_RBUTTONUP,
        };
        if hwnd == 0 {
            return false;
        }
        let Some((_, _, w, h)) = window_rect(hwnd) else {
            return false;
        };
        let x = (w / 2).max(1);
        let y = (h / 2).max(1);
        let lparam = ((y << 16) | (x & 0xffff)) as isize;
        unsafe {
            PostMessageW(hwnd as _, WM_RBUTTONDOWN, 0, lparam);
            PostMessageW(hwnd as _, WM_RBUTTONUP, 0, lparam);
        }
        true
    }

    /// 光标现在在屏幕上的物理像素坐标。
    pub fn cursor_position() -> (i32, i32) {
        unsafe {
            let mut point = POINT { x: 0, y: 0 };
            if GetCursorPos(&mut point) == 0 {
                return (0, 0);
            }
            (point.x, point.y)
        }
    }

    /// 鼠标左键现在是不是按着（`GetAsyncKeyState` 的最高位）。
    ///
    /// 取色只能用轮询：没有全局鼠标钩子，也不值得为这个装一个。
    pub fn left_button_down() -> bool {
        use windows_sys::Win32::UI::Input::KeyboardAndMouse::{GetAsyncKeyState, VK_LBUTTON};
        unsafe { (GetAsyncKeyState(VK_LBUTTON as i32) as u16 & 0x8000) != 0 }
    }

    /// 读屏幕上某个点的颜色（`0xRRGGBB`）。
    ///
    /// `GetDC(NULL)` 拿的是整个屏幕的 DC，`GetPixel` 返回的是**合成之后**的像素，
    /// 所以拿到的是用户眼睛看到的那个颜色。受保护内容 / 独占全屏下会失败，返回 `None`。
    pub fn screen_color_at(x: i32, y: i32) -> Option<u32> {
        use windows_sys::Win32::Graphics::Gdi::{GetDC, GetPixel, ReleaseDC};
        unsafe {
            let hdc = GetDC(std::ptr::null_mut());
            if hdc.is_null() {
                return None;
            }
            let color = GetPixel(hdc, x, y);
            ReleaseDC(std::ptr::null_mut(), hdc);
            // CLR_INVALID = 0xFFFFFFFF
            if color == u32::MAX {
                return None;
            }
            // COLORREF 是 0x00BBGGRR，转成 0xRRGGBB
            Some(((color & 0xff) << 16) | (color & 0xff00) | ((color >> 16) & 0xff))
        }
    }

    /// 光标下面的颜色（取色按钮用）。
    pub fn screen_color_at_cursor() -> Option<u32> {
        let (x, y) = cursor_position();
        screen_color_at(x, y)
    }

    /// 藏起来（池里停放的窗口用）。
    pub fn hide_window(hwnd: isize) {
        unsafe {
            ShowWindow(hwnd as HWND, SW_HIDE);
        }
    }

    /// 把「暂时用不到的物理内存」还给系统（工作集裁剪）。
    ///
    /// 平台初始化时就已经建好了 D3D 设备，驱动页和交换链缓冲加起来四十多 MB
    /// 常驻着。菜单关掉、窗口池也回收之后，这些页全是「冷的」—— 收回去以后
    /// 任务管理器里的数字从七十多兆掉到几兆，下次弹出再从备用列表拉回来
    /// （实测只多 50ms 左右，比一直占着七十兆划算）。
    ///
    /// **只在彻底空闲时调**：启动阶段或者菜单开着的时候裁，会把正在用的
    /// 驱动页也赶出去，下一次弹出要多等好几百毫秒（实测 700ms）。
    pub fn trim_working_set() {
        use windows_sys::Win32::System::Threading::{GetCurrentProcess, SetProcessWorkingSetSize};
        // -1 / -1 = EmptyWorkingSet 的等价写法（文档里给的标准用法）
        unsafe {
            SetProcessWorkingSetSize(GetCurrentProcess(), usize::MAX, usize::MAX);
        }
    }

    /// 显示出来但不抢焦点。
    pub fn show_window(hwnd: isize) {
        unsafe {
            ShowWindow(hwnd as HWND, SW_SHOWNOACTIVATE);
        }
    }

    /// 整个窗口的不透明度（0.0~1.0）。
    ///
    /// GPUI 窗口（菜单 / OSD / 提示条）由 DirectComposition 的 visual opacity 实现，
    /// 不再给 DirectComposition 窗口加 `WS_EX_LAYERED`：分层窗口会让进程空转
    /// （设置窗口、切 tab 卡顿），还会和 GPU 合成冲突。外部程序窗口仍退回
    /// `SetLayeredWindowAttributes`（在 GPUI 平台层里做兜底）。
    pub fn set_window_opacity(hwnd: isize, opacity: f32) {
        if hwnd == 0 {
            return;
        }
        gpui_platform::set_window_opacity(hwnd, opacity);
    }

    // -----------------------------------------------------------------------
    // 从程序里抠图标
    // -----------------------------------------------------------------------

    /// 把 `.exe` / `.lnk` / `.ico` 的图标读成 RGBA 像素（`size` 只是给 shell 的提示）。
    ///
    /// 两步：
    /// 1. `ExtractIconExW` 拿 `HICON`（读不到就退到 `SHGetFileInfoW`，它对快捷方式、
    ///    文件夹、甚至没有内嵌图标的 exe 都有效）；
    /// 2. `GetIconInfo` 拆成「颜色位图 + 掩码位图」，`GetDIBits` 读成 32 位像素，
    ///    再用掩码补 alpha（老式 24 位图标没有 alpha 通道，全靠掩码说哪里透明）。
    pub fn icon_pixels(path: &str, size: u32) -> Option<(u32, u32, Vec<u8>)> {
        let wide: Vec<u16> = path.encode_utf16().chain(std::iter::once(0)).collect();
        let mut large: HICON = std::ptr::null_mut();
        let mut small: HICON = std::ptr::null_mut();
        let extracted =
            unsafe { ExtractIconExW(wide.as_ptr(), 0, &mut large, &mut small, 1) } as usize;
        let mut icon = if !large.is_null() { large } else { small };
        // 多出来的那个句柄要还回去
        if !large.is_null() && !small.is_null() {
            unsafe { DestroyIcon(small) };
            icon = large;
        }
        if extracted == 0 || icon.is_null() {
            let mut info: SHFILEINFOW = unsafe { std::mem::zeroed() };
            let ok = unsafe {
                SHGetFileInfoW(
                    wide.as_ptr(),
                    0,
                    &mut info,
                    std::mem::size_of::<SHFILEINFOW>() as u32,
                    SHGFI_ICON | SHGFI_LARGEICON,
                )
            };
            if ok == 0 || info.hIcon.is_null() {
                return None;
            }
            icon = info.hIcon;
        }
        let pixels = icon_to_rgba(icon, size);
        unsafe { DestroyIcon(icon) };
        pixels
    }

    fn icon_to_rgba(icon: HICON, size: u32) -> Option<(u32, u32, Vec<u8>)> {
        unsafe {
            let mut info: ICONINFO = std::mem::zeroed();
            if GetIconInfo(icon, &mut info) == 0 {
                return None;
            }
            let mut result = None;
            if !info.hbmColor.is_null() {
                result = bitmap_to_rgba(info.hbmColor, size);
            }
            if result.is_none() && !info.hbmMask.is_null() {
                // 单色图标：掩码本身当灰度图用
                result = mask_to_rgba(info.hbmMask, size);
            }
            if !info.hbmColor.is_null() {
                DeleteObject(info.hbmColor as HGDIOBJ);
            }
            if !info.hbmMask.is_null() {
                DeleteObject(info.hbmMask as HGDIOBJ);
            }
            result
        }
    }

    /// 位图尺寸（拿不到就用调用方给的 `fallback`）。
    unsafe fn bitmap_size(hbm: HBITMAP, fallback: u32) -> (u32, u32) {
        use windows_sys::Win32::Graphics::Gdi::GetObjectW;
        let mut bitmap: BITMAP = std::mem::zeroed();
        let ok = GetObjectW(
            hbm as HGDIOBJ,
            std::mem::size_of::<BITMAP>() as i32,
            &mut bitmap as *mut BITMAP as *mut c_void,
        );
        if ok == 0 || bitmap.bmWidth <= 0 || bitmap.bmHeight <= 0 {
            (fallback, fallback)
        } else {
            (bitmap.bmWidth as u32, bitmap.bmHeight as u32)
        }
    }

    /// 32 位位图 → RGBA；alpha 全 0 时用掩码补。
    unsafe fn bitmap_to_rgba(hbm: HBITMAP, fallback: u32) -> Option<(u32, u32, Vec<u8>)> {
        let (width, height) = bitmap_size(hbm, fallback);
        let mut pixels = read_dib(hbm, width, height, 32)?;
        // `GetDIBits` 给的是 BGRA：换成 RGBA，顺便看 alpha 有没有内容
        let mut has_alpha = false;
        for pixel in pixels.chunks_exact_mut(4) {
            pixel.swap(0, 2);
            if pixel[3] != 0 {
                has_alpha = true;
            }
        }
        if !has_alpha {
            for pixel in pixels.chunks_exact_mut(4) {
                pixel[3] = 255;
            }
        }
        Some((width, height, pixels))
    }

    /// 1 位掩码位图 → 黑/白 RGBA（老式图标兜底）。
    unsafe fn mask_to_rgba(hbm: HBITMAP, fallback: u32) -> Option<(u32, u32, Vec<u8>)> {
        let (width, height) = bitmap_size(hbm, fallback);
        let bits = read_dib(hbm, width, height, 1)?;
        let stride = ((width as usize + 31) / 32) * 4;
        let mut pixels = vec![0u8; width as usize * height as usize * 4];
        for y in 0..height as usize {
            for x in 0..width as usize {
                let byte = bits.get(y * stride + x / 8).copied().unwrap_or(0);
                let set = (byte >> (7 - (x % 8))) & 1 == 1;
                let value = if set { 0 } else { 255 };
                let at = (y * width as usize + x) * 4;
                pixels[at] = value;
                pixels[at + 1] = value;
                pixels[at + 2] = value;
                pixels[at + 3] = 255;
            }
        }
        Some((width, height, pixels))
    }

    /// 用一块 32bpp 的 DIB 把位图读成像素（自顶向下，行不补齐）。
    unsafe fn read_dib(hbm: HBITMAP, width: u32, height: u32, bits: u16) -> Option<Vec<u8>> {
        if width == 0 || height == 0 {
            return None;
        }
        let bpp = bits as usize;
        let stride = if bpp == 1 {
            ((width as usize + 31) / 32) * 4
        } else {
            width as usize * 4
        };
        let mut buffer = vec![0u8; stride * height as usize];

        let mut info: BITMAPINFO = std::mem::zeroed();
        info.bmiHeader = BITMAPINFOHEADER {
            biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: width as i32,
            // 负数 = 自顶向下，省得自己翻转
            biHeight: -(height as i32),
            biPlanes: 1,
            biBitCount: bits,
            biCompression: BI_RGB,
            ..std::mem::zeroed()
        };

        let hdc = CreateCompatibleDC(std::ptr::null_mut());
        if hdc.is_null() {
            return None;
        }
        let lines = GetDIBits(
            hdc,
            hbm,
            0,
            height,
            buffer.as_mut_ptr() as *mut c_void,
            &mut info,
            DIB_RGB_COLORS,
        );
        DeleteDC(hdc);
        (lines != 0).then_some(buffer)
    }

    /// 注入一条「按键组合」序列，例如 `Ctrl+S` 或者 `Ctrl+A Delete`。
    ///
    /// 用 `SendInput` 而不是 `keybd_event`（后者已废弃，而且在 UAC 提权窗口上会被丢）。
    /// 语法：空格分隔多次按键，`+` 连接同一次按键里的修饰键与主键。
    pub fn send_keys(input: &str) -> Result<(), String> {
        use windows_sys::Win32::UI::Input::KeyboardAndMouse::{SendInput, INPUT};

        let mut events: Vec<INPUT> = Vec::new();
        for combo in input.split_whitespace() {
            let mut mods: Vec<u16> = Vec::new();
            let mut main: Option<u16> = None;
            for part in combo.split('+') {
                let token = part.trim();
                if token.is_empty() {
                    continue;
                }
                let lower = token.to_ascii_lowercase();
                // 左右分开的修饰键走各自的虚拟键，通用的还是 VK_CONTROL 那一套
                if let Some(vk) = modifier_key(&lower) {
                    if !mods.contains(&vk) {
                        mods.push(vk);
                    }
                    continue;
                }
                main = Some(virtual_key(&lower).ok_or_else(|| format!("认不出的按键 {token:?}"))?);
            }
            let Some(main) = main else {
                return Err(format!("{combo:?} 里没有主键"));
            };
            for key in &mods {
                events.push(key_input(*key, false));
            }
            events.push(key_input(main, false));
            events.push(key_input(main, true));
            for key in mods.iter().rev() {
                events.push(key_input(*key, true));
            }
        }

        if events.is_empty() {
            return Ok(());
        }
        let sent = unsafe {
            SendInput(
                events.len() as u32,
                events.as_ptr(),
                std::mem::size_of::<INPUT>() as i32,
            )
        };
        if sent as usize != events.len() {
            return Err(format!("SendInput 只送出 {sent}/{} 条", events.len()));
        }
        Ok(())
    }

    /// 注入一段文本（走 Unicode 输入，不碰剪贴板，中文也能打）。
    /// 「发送文本」但认识 `{Enter}` `{Tab}` `{Backspace}` 这类按键记号。
    ///
    /// 为什么需要：`send_text` 走的是 Unicode 注入，`{Enter}` 会**原样打出**
    /// 大括号；可用户写「发送文本」时十有八九想的是「打这段字，中间按一下回车」。
    ///
    /// 规则（和 AHK 的 Send 一致）：
    /// - `{Enter}` `{Tab}` `{Backspace}` `{Esc}` `{Left}` `{Space}` `{F5}`
    ///   `{Ctrl+S}` 这类 → 当成按键按一下
    /// - `{{` → 一个字面的 `{`；`}}` → 一个字面的 `}`
    /// - 认不出来的 `{xxx}` **原样保留**（宁可打出大括号，也不能把内容吃掉）
    /// 剪贴板全量快照（AHK 的 `ClipboardAll`）。
    pub struct ClipboardSnapshot {
        /// (格式, 原始字节) —— 只收 HGLOBAL 类格式
        pub blocks: Vec<(u32, Vec<u8>)>,
        /// CF_BITMAP 是 GDI 位图句柄，不是 HGLOBAL，单独复制一份留着
        pub bitmap: Option<isize>,
    }

    /// 把剪贴板里**所有格式**都存下来（图片、RTF、HTML、自定义格式都在内）。
    ///
    /// AHK 的 `ClipboardAll` 就是干这个的：临时用一下剪贴板，用完原样还回去，
    /// 不该把用户的图片/富文本弄没。
    ///
    /// 存不了的几类：延迟渲染格式（0x0080~0x00FF，句柄为空）、
    /// 增强图元（CF_ENHMETAFILE）、调色板（CF_PALETTE）、图元（CF_METAFILEPICT）——
    /// 它们不是普通内存块，强行拷会拷出错的东西，宁可跳过。
    pub fn clipboard_snapshot() -> Option<ClipboardSnapshot> {
        use windows_sys::Win32::System::DataExchange::{
            EnumClipboardFormats, GetClipboardData,
        };
        use windows_sys::Win32::System::Memory::{GlobalLock, GlobalSize, GlobalUnlock};
        use windows_sys::Win32::UI::WindowsAndMessaging::{CopyImage, IMAGE_BITMAP};
        const CF_BITMAP: u32 = 2;
        const CF_METAFILEPICT: u32 = 3;
        const CF_PALETTE: u32 = 9;
        const CF_ENHMETAFILE: u32 = 14;
        unsafe {
            if !open_clipboard() {
                return None;
            }
            let mut blocks: Vec<(u32, Vec<u8>)> = Vec::new();
            let mut bitmap: Option<isize> = None;
            let mut format = 0u32;
            loop {
                format = EnumClipboardFormats(format);
                if format == 0 {
                    break;
                }
                if (0x0080..=0x00FF).contains(&format) {
                    continue; // 延迟渲染 / 私有格式，没有实体数据
                }
                let handle = GetClipboardData(format);
                if handle.is_null() {
                    continue;
                }
                if format == CF_BITMAP {
                    let copy = CopyImage(handle, IMAGE_BITMAP, 0, 0, 0);
                    if !copy.is_null() {
                        bitmap = Some(copy as isize);
                    }
                    continue;
                }
                if format == CF_METAFILEPICT || format == CF_PALETTE || format == CF_ENHMETAFILE {
                    continue;
                }
                let size = GlobalSize(handle);
                if size == 0 {
                    continue;
                }
                let pointer = GlobalLock(handle) as *const u8;
                if pointer.is_null() {
                    continue;
                }
                let bytes = std::slice::from_raw_parts(pointer, size).to_vec();
                GlobalUnlock(handle);
                blocks.push((format, bytes));
            }
            CloseClipboard();
            Some(ClipboardSnapshot { blocks, bitmap })
        }
    }

    /// 把快照原样放回剪贴板（快照被消费：里面的 GDI 句柄交给剪贴板了）。
    pub fn clipboard_restore(snapshot: ClipboardSnapshot) {
        use windows_sys::Win32::System::Memory::{
            GlobalAlloc, GlobalLock, GlobalUnlock, GMEM_MOVEABLE,
        };
        const CF_BITMAP: u32 = 2;
        unsafe {
            if !open_clipboard() {
                return;
            }
            EmptyClipboard();
            for (format, bytes) in snapshot.blocks {
                let memory = GlobalAlloc(GMEM_MOVEABLE, bytes.len());
                if memory.is_null() {
                    continue;
                }
                let pointer = GlobalLock(memory) as *mut u8;
                if pointer.is_null() {
                    continue;
                }
                std::ptr::copy_nonoverlapping(bytes.as_ptr(), pointer, bytes.len());
                GlobalUnlock(memory);
                SetClipboardData(format, memory as HANDLE);
            }
            if let Some(bitmap) = snapshot.bitmap {
                SetClipboardData(CF_BITMAP, bitmap as HANDLE);
            }
            CloseClipboard();
        }
    }

    /// 用剪贴板粘贴：写剪贴板 → `Ctrl+V` → 等它粘完 → **还原原来的剪贴板**。
    ///
    /// 为什么不直接用 `send_text`：终端、部分 Electron 应用（VS Code 终端、
    /// 某些聊天工具）不吃 Unicode 注入，但一定吃 `Ctrl+V`。
    ///
    /// 还原只做到「文本」这一层：原来剪贴板里是图片 / 文件的话还原不回去
    /// （只能清空），这一点在设置页的提示里写清楚了。
    pub fn paste_text(text: &str, wait_ms: u64) -> Result<(), String> {
        // 先整份备份（文本、图片、RTF、自定义格式全在），用完原样还回去
        let snapshot = clipboard_snapshot();
        // 写进去之后**读回核对**：剪贴板可能被别的程序锁着，写失败的话
        // 直接按 Ctrl+V 只会粘出一片空白（实测踩过）。写不成就退回直接注入。
        let mut written = false;
        for _ in 0..5 {
            write_clipboard_text(text);
            std::thread::sleep(std::time::Duration::from_millis(20));
            if read_clipboard_text().as_deref() == Some(text) {
                written = true;
                break;
            }
        }
        if !written {
            if let Some(snapshot) = snapshot {
                clipboard_restore(snapshot);
            }
            return send_text(text);
        }
        let sent = send_keys("Ctrl+V");
        // 给目标程序留出真正粘贴的时间（每条动作可以自己配），然后还原
        std::thread::sleep(std::time::Duration::from_millis(wait_ms.clamp(30, 3000)));
        match snapshot {
            Some(snapshot) => clipboard_restore(snapshot),
            // 备份失败（剪贴板被别人锁着）：至少别把自己的内容留在里面
            None => write_clipboard_text(""),
        }
        sent
    }

    pub fn send_text_with_keys(text: &str) -> Result<(), String> {
        let mut literal = String::new();
        let mut chars = text.chars().peekable();
        let flush = |literal: &mut String| -> Result<(), String> {
            if literal.is_empty() {
                return Ok(());
            }
            let chunk = std::mem::take(literal);
            send_text(&chunk)?;
            // 文本（`KEYEVENTF_UNICODE`）进目标窗口是**异步**的，按键事件却立刻
            // 处理：不等一下的话顺序会反过来 —— `第一{Enter}第二` 实测打出来是
            // 「回车、第一、第二」（回车跑到前面去了）。给它十几毫秒落地。
            std::thread::sleep(std::time::Duration::from_millis(18));
            Ok(())
        };
        while let Some(ch) = chars.next() {
            match ch {
                '{' => {
                    if chars.peek() == Some(&'{') {
                        chars.next();
                        literal.push('{');
                        continue;
                    }
                    let mut token = String::new();
                    let mut closed = false;
                    for next in chars.by_ref() {
                        if next == '}' {
                            closed = true;
                            break;
                        }
                        token.push(next);
                    }
                    if !closed {
                        // 没闭合：当普通字符
                        literal.push('{');
                        literal.push_str(&token);
                        continue;
                    }
                    if token.is_empty() {
                        literal.push_str("{}");
                        continue;
                    }
                    // **先把前面攒的文本送出去**，再按这个键 —— 顺序反了就会打成
                    // 「回车、第一、第二」（实测过）。
                    flush(&mut literal)?;
                    match send_keys(&token) {
                        Ok(()) => std::thread::sleep(std::time::Duration::from_millis(12)),
                        Err(_) => {
                            // 认不出来的记号：原样打出去
                            literal.push('{');
                            literal.push_str(&token);
                            literal.push('}');
                        }
                    }
                }
                '}' => {
                    if chars.peek() == Some(&'}') {
                        chars.next();
                    }
                    literal.push('}');
                }
                other => literal.push(other),
            }
        }
        flush(&mut literal)
    }

    pub fn send_text(text: &str) -> Result<(), String> {
        use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
            SendInput, INPUT, INPUT_0, INPUT_KEYBOARD, KEYBDINPUT, KEYEVENTF_KEYUP,
            KEYEVENTF_UNICODE,
        };

        let mut events: Vec<INPUT> = Vec::new();
        for unit in text.encode_utf16() {
            for up in [false, true] {
                let flags = if up {
                    KEYEVENTF_UNICODE | KEYEVENTF_KEYUP
                } else {
                    KEYEVENTF_UNICODE
                };
                events.push(INPUT {
                    r#type: INPUT_KEYBOARD,
                    Anonymous: INPUT_0 {
                        ki: KEYBDINPUT {
                            wVk: 0,
                            wScan: unit,
                            dwFlags: flags,
                            time: 0,
                            dwExtraInfo: INJECT_MAGIC,
                        },
                    },
                });
            }
        }
        if events.is_empty() {
            return Ok(());
        }
        let sent = unsafe {
            SendInput(
                events.len() as u32,
                events.as_ptr(),
                std::mem::size_of::<INPUT>() as i32,
            )
        };
        if sent as usize != events.len() {
            return Err(format!("SendInput 只送出 {sent}/{} 条", events.len()));
        }
        Ok(())
    }

    /// 虚拟键码（表里没有的返回 `None`）。
    /// 按住键点击：`keys` 里的键此刻是否全部按着（且没按到没写的 Ctrl/Shift/Alt/Win 族）。
    /// 返回参与判定的键数（越多越具体）；解析不出来 / 没按全 → None。
    /// 支持修饰键、CapsLock、任意 AHK 键名和组合（`Ctrl+Shift` / `CapsLock` / `Ctrl+F8`）。
    pub fn keys_held_count(keys: &str) -> Option<usize> {
        keys_held_count_ex(keys, None)
    }

    /// 同上；`assume_mouse` 是「刚刚被按下、触发这次判定的那个鼠标键」（1 左 2 右
    /// 4 中 5 侧1 6 侧2）。鼠标键事件里这个键的事件已经送到、异步按键状态可能
    /// 还没更新，按「它此刻确实按着」算。
    pub fn keys_held_count_ex(keys: &str, assume_mouse: Option<u8>) -> Option<usize> {
        use windows_sys::Win32::UI::Input::KeyboardAndMouse::GetAsyncKeyState;
        let mut tokens: Vec<(u16, u8)> = Vec::new();
        for part in keys.split('+') {
            let part = part.trim();
            if part.is_empty() {
                continue;
            }
            let lower = part.to_ascii_lowercase();
            let (vk, family, mouse_code) = if let Some(code) = mouse_button_token(part) {
                let vk = match code {
                    1 => 0x01u16,
                    2 => 0x02u16,
                    4 => 0x04u16,
                    5 => 0x05u16,
                    6 => 0x06u16,
                    _ => 0u16,
                };
                (vk, 0u8, Some(code))
            } else {
                let (vk, family) = match lower.as_str() {
                    "ctrl" | "control" => (0u16, 1u8),
                    "lctrl" | "leftctrl" => (0xA2u16, 1u8),
                    "rctrl" | "rightctrl" => (0xA3u16, 1u8),
                    "shift" => (0u16, 2u8),
                    "lshift" | "leftshift" => (0xA0u16, 2u8),
                    "rshift" | "rightshift" => (0xA1u16, 2u8),
                    "alt" => (0u16, 3u8),
                    "lalt" | "leftalt" => (0xA4u16, 3u8),
                    "ralt" | "rightalt" => (0xA5u16, 3u8),
                    "win" | "lwin" | "super" | "cmd" | "meta" => (0x5Bu16, 4u8),
                    "rwin" => (0x5Cu16, 4u8),
                    _ => (virtual_key(part)?, 0u8),
                };
                (vk, family, None)
            };
            let assumed = mouse_code.is_some() && mouse_code == assume_mouse;
            if !assumed {
                unsafe {
                    let is_down = |code: i32| (GetAsyncKeyState(code) as u16 & 0x8000) != 0;
                    let pressed = match (family, vk) {
                        (1, 0) => is_down(0xA2) || is_down(0xA3),
                        (2, 0) => is_down(0xA0) || is_down(0xA1),
                        (3, 0) => is_down(0xA4) || is_down(0xA5),
                        (4, 0x5B) => is_down(0x5B) || is_down(0x5C),
                        _ => is_down(vk as i32),
                    };
                    if !pressed {
                        return None;
                    }
                }
            }
            if !tokens.iter().any(|(seen_vk, seen_fam)| *seen_vk == vk && *seen_fam == family) {
                tokens.push((vk, family));
            }
        }
        if tokens.is_empty() {
            return None;
        }
        // 没写的修饰键族不许按着：按 Ctrl+Shift 时不会误触发只写了 Ctrl 的那条
        let used = |fam: u8| tokens.iter().any(|(_, f)| *f == fam);
        unsafe {
            let any_down = |a: i32, b: i32| {
                (GetAsyncKeyState(a) as u16 & 0x8000) != 0
                    || (GetAsyncKeyState(b) as u16 & 0x8000) != 0
            };
            if !used(1) && any_down(0xA2, 0xA3) {
                return None;
            }
            if !used(2) && any_down(0xA0, 0xA1) {
                return None;
            }
            if !used(3) && any_down(0xA4, 0xA5) {
                return None;
            }
            if !used(4) && any_down(0x5B, 0x5C) {
                return None;
            }
        }
        Some(tokens.len())
    }

    /// 鼠标键写法（AHK 风格 / 中文）→ 编号：1 左 2 右 4 中 5 侧1 6 侧2。
    pub fn mouse_button_token(name: &str) -> Option<u8> {
        match name.trim().to_ascii_lowercase().as_str() {
            "lbutton" | "leftbutton" | "mouseleft" | "左键" => Some(1),
            "rbutton" | "rightbutton" | "mouseright" | "右键" => Some(2),
            "mbutton" | "middlebutton" | "mousemiddle" | "中键" => Some(4),
            "xbutton1" | "x1button" | "side1" | "侧键1" => Some(5),
            "xbutton2" | "x2button" | "side2" | "侧键2" => Some(6),
            _ => None,
        }
    }

    /// 「某个进程是否在运行」条件用：当前运行进程的 exe 名（短 TTL 缓存）。
    pub fn matching_process_names() -> Vec<String> {
        use std::cell::RefCell;
        thread_local! {
            static CACHE: RefCell<Option<(std::time::Instant, Vec<String>)>> = const { RefCell::new(None) };
        }
        CACHE.with(|slot| {
            if let Some((at, names)) = slot.borrow().as_ref() {
                if at.elapsed() < std::time::Duration::from_millis(300) {
                    return names.clone();
                }
            }
            let names = running_process_names();
            *slot.borrow_mut() = Some((std::time::Instant::now(), names.clone()));
            names
        })
    }

    /// 「窗口是否存在」条件用：顶层窗口的 `(标题, 类名, 进程 exe 名)`。
    /// `include_hidden == true` 时包含不可见的后台 / 隐藏窗口。短 TTL 缓存。
    pub fn window_facts(include_hidden: bool) -> Vec<(String, String, String)> {
        use std::cell::RefCell;
        use windows_sys::Win32::Foundation::{LPARAM, BOOL};
        use windows_sys::Win32::UI::WindowsAndMessaging::{
            EnumWindows, GetClassNameW, GetWindowTextW, IsWindowVisible,
        };
        type Row = (String, String, String);
        thread_local! {
            static CACHE: RefCell<Option<(std::time::Instant, Vec<Row>, Vec<Row>)>> = const { RefCell::new(None) };
        }
        CACHE.with(|slot| {
            let fresh = {
                let borrow = slot.borrow();
                borrow.as_ref().and_then(|(at, visible, all)| {
                    if at.elapsed() < std::time::Duration::from_millis(250) {
                        Some(if include_hidden { all.clone() } else { visible.clone() })
                    } else {
                        None
                    }
                })
            };
            if let Some(list) = fresh {
                return list;
            }
            unsafe extern "system" fn walk(hwnd: HWND, lparam: LPARAM) -> BOOL {
                let out = &mut *(lparam as *mut Vec<(bool, Row)>);
                let visible = IsWindowVisible(hwnd) != 0;
                let mut class = [0u16; 256];
                let clen = GetClassNameW(hwnd, class.as_mut_ptr(), class.len() as i32);
                let class_name = String::from_utf16_lossy(&class[..clen.max(0) as usize]);
                let mut title = [0u16; 512];
                let tlen = GetWindowTextW(hwnd, title.as_mut_ptr(), title.len() as i32);
                let title_text = String::from_utf16_lossy(&title[..tlen.max(0) as usize]);
                let exe = process_name_of_window(hwnd as isize).unwrap_or_default();
                out.push((visible, (title_text, class_name, exe)));
                1
            }
            let mut rows: Vec<(bool, Row)> = Vec::new();
            unsafe {
                EnumWindows(Some(walk), &mut rows as *mut _ as LPARAM);
            }
            let all: Vec<Row> = rows.iter().map(|(_, row)| row.clone()).collect();
            let visible: Vec<Row> = rows
                .iter()
                .filter(|(visible, _)| *visible)
                .map(|(_, row)| row.clone())
                .collect();
            *slot.borrow_mut() = Some((std::time::Instant::now(), visible.clone(), all.clone()));
            if include_hidden { all } else { visible }
        })
    }

    pub(crate) fn virtual_key(name: &str) -> Option<u16> {
        let lower = name.to_ascii_lowercase();
        let mut chars = lower.chars();
        if let (Some(ch), None) = (chars.next(), chars.next()) {
            if ch.is_ascii_alphabetic() {
                return Some(ch.to_ascii_uppercase() as u16);
            }
            if ch.is_ascii_digit() {
                return Some(ch as u16);
            }
        }
        if let Some(rest) = lower.strip_prefix('f') {
            if let Ok(number) = rest.parse::<u16>() {
                // F1–F24：前 12 个是 0x70 起，后 12 个接着往下排
                if (1..=24).contains(&number) {
                    return Some(0x70 + number - 1);
                }
            }
        }
        // AHK 风格的 Numpad* 名字（键位表上就是 `NumpadDown` / `NumpadIns` 这些）：
        // 它们和 `Num2` / `NumIns` 是同一个键，NumLock 关的时候尤其要认出来
        if let Some(rest) = lower.strip_prefix("numpad") {
            // NumLock **关**那一套（AHK 的第二个名字）：加 0x100 区分，
            // 这样「关着设的键」和「开着设的键」是两个独立热键。
            let code = match rest {
                "ins" => 0x160,
                "end" => 0x161,
                "down" => 0x162,
                "pgdn" => 0x163,
                "left" => 0x164,
                "clear" => 0x165,
                "right" => 0x166,
                "home" => 0x167,
                "up" => 0x168,
                "pgup" => 0x169,
                "del" => 0x16E,
                // 数字名 / 点 / 运算符：没有 ON/OFF 之分，用 NumLock 开的那套
                "0" | "1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9" => {
                    0x60 + rest.parse::<u16>().unwrap_or(0)
                }
                "mult" => 0x6A,
                "add" => 0x6B,
                "sub" => 0x6D,
                "dot" | "." => 0x6E,
                "div" => 0x6F,
                "enter" => 0x0D,
                _ => 0,
            };
            if code != 0 {
                return Some(code);
            }
        }
        // 小键盘（键位表用的是 `Num7` / `NumAdd` 这种写法）
        if let Some(rest) = lower.strip_prefix("num") {
            let code = match rest {
                "0" => 0x60,
                "1" => 0x61,
                "2" => 0x62,
                "3" => 0x63,
                "4" => 0x64,
                "5" => 0x65,
                "6" => 0x66,
                "7" => 0x67,
                "8" => 0x68,
                "9" => 0x69,
                // 方向名 = NumLock 关的那一套
                "ins" => 0x160,
                "end" => 0x161,
                "down" => 0x162,
                "pgdn" => 0x163,
                "left" => 0x164,
                "clear" => 0x165,
                "right" => 0x166,
                "home" => 0x167,
                "up" => 0x168,
                "pgup" => 0x169,
                "del" => 0x16E,
                "*" | "mul" => 0x6A,
                "+" | "add" => 0x6B,
                "-" | "sub" => 0x6D,
                "." | "dot" => 0x6E,
                "/" | "div" => 0x6F,
                "enter" => 0x0D,
                "lock" => 0x90,
                _ => 0,
            };
            if code != 0 {
                return Some(code);
            }
        }
        let code = match lower.as_str() {
            // 多媒体键 / 浏览器键 / 启动键：名字和 AHK 一样（`Volume_Up`、
            // `Media_Play_Pause` …），从 AHK 脚本里抄过来的写法能直接用。
            "volume_mute" | "volumemute" => 0xAD,
            "volume_down" | "volumedown" => 0xAE,
            "volume_up" | "volumeup" => 0xAF,
            "media_next" | "medianext" | "nexttrack" => 0xB0,
            "media_prev" | "mediaprev" | "prevtrack" => 0xB1,
            "media_stop" | "mediastop" => 0xB2,
            "media_play_pause" | "mediaplaypause" | "playpause" => 0xB3,
            "launch_mail" | "launchmail" => 0xB4,
            "launch_media" | "launchmedia" => 0xB5,
            "launch_app1" | "launchapp1" => 0xB6,
            "launch_app2" | "launchapp2" => 0xB7,
            "browser_back" | "browserback" => 0xA6,
            "browser_forward" | "browserforward" => 0xA7,
            "browser_refresh" | "browserrefresh" => 0xA8,
            "browser_stop" | "browserstop" => 0xA9,
            "browser_search" | "browsersearch" => 0xAA,
            "browser_favorites" | "browserfavorites" => 0xAB,
            "browser_home" | "browserhome" => 0xAC,
            "sleep" => 0x5F,
            "enter" | "return" => 0x0D,
            "esc" | "escape" => 0x1B,
            "tab" => 0x09,
            "space" | "spacebar" => 0x20,
            "backspace" | "back" => 0x08,
            "delete" | "del" => 0x2E,
            "insert" | "ins" => 0x2D,
            "home" => 0x24,
            "end" => 0x23,
            "pageup" | "pgup" => 0x21,
            "pagedown" | "pgdn" => 0x22,
            "up" => 0x26,
            "down" => 0x28,
            "left" => 0x25,
            "right" => 0x27,
            // ---- 以前漏掉的那些键（用户报 `Clear` 设不了，这里补齐 AHK v1 的名字） ----
            // 主键盘区上那些「有键位但名字不常用」的
            "clear" | "numpadclear" => 0x0C,
            "help" => 0x2F,
            "select" => 0x29,
            "print" => 0x2A,
            "execute" | "exec" => 0x2B,
            "separator" => 0x6C,
            "break" | "pause_break" => 0x13,
            "power" => 0x5E,
            "attn" => 0xF6,
            "crsel" => 0xF7,
            "exsel" => 0xF8,
            "eraseeof" => 0xF9,
            "play" => 0xFA,
            "zoom" => 0xFB,
            "pa1" => 0xFD,
            // 输入法 / 日韩键盘
            "kana" | "hangul" => 0x15,
            "junja" => 0x17,
            "final" => 0x18,
            "hanja" | "kanji" => 0x19,
            "convert" => 0x1C,
            "nonconvert" | "non_convert" => 0x1D,
            "accept" => 0x1E,
            "modechange" | "mode_change" => 0x1F,
            "process" => 0xE5,
            // OEM 键的 AHK 写法（和我们已有的符号写法并存）
            "oem_1" => 0xBA,
            "oem_plus" => 0xBB,
            "oem_comma" => 0xBC,
            "oem_minus" => 0xBD,
            "oem_period" => 0xBE,
            "oem_2" => 0xBF,
            "oem_3" => 0xC0,
            "oem_4" => 0xDB,
            "oem_5" => 0xDC,
            "oem_6" => 0xDD,
            "oem_7" => 0xDE,
            "oem_8" => 0xDF,
            "oem_102" => 0xE2,
            "capslock" => 0x14,
            "numlock" => 0x90,
            "scrolllock" | "scr" => 0x91,
            "pause" => 0x13,
            "menu" | "apps" => 0x5D,
            "printscreen" | "prtsc" => 0x2C,
            "-" => 0xBD,
            "=" => 0xBB,
            "[" => 0xDB,
            "]" => 0xDD,
            "\\" => 0xDC,
            ";" => 0xBA,
            "'" => 0xDE,
            "," => 0xBC,
            "." => 0xBE,
            "/" => 0xBF,
            "`" => 0xC0,
            _ => return None,
        };
        Some(code)
    }

    /// 修饰键 → 虚拟键码（左右分开）。
    ///
    /// 发送按键是往系统里真注入，所以 `LCtrl` / `RCtrl` 能各管各的；
    /// 全局快捷键那边（`RegisterHotKey`）做不到，只能在注册时合成一个。
    fn modifier_key(lower: &str) -> Option<u16> {
        let code = match lower {
            "ctrl" | "control" => 0x11,
            "lctrl" | "leftctrl" => 0xA2,
            "rctrl" | "rightctrl" => 0xA3,
            "shift" => 0x10,
            "lshift" | "leftshift" => 0xA0,
            "rshift" | "rightshift" => 0xA1,
            "alt" => 0x12,
            "lalt" | "leftalt" => 0xA4,
            "ralt" | "rightalt" => 0xA5,
            "win" | "super" | "cmd" | "meta" | "lwin" => 0x5B,
            "rwin" => 0x5C,
            _ => return None,
        };
        Some(code)
    }

    /// 一次「按下 / 抬起」的键盘事件。
    fn key_input(vk: u16, up: bool) -> windows_sys::Win32::UI::Input::KeyboardAndMouse::INPUT {
        use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
            INPUT, INPUT_0, INPUT_KEYBOARD, KEYBDINPUT, KEYEVENTF_KEYUP,
        };
        INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 {
                ki: KEYBDINPUT {
                    wVk: vk,
                    wScan: 0,
                    dwFlags: if up { KEYEVENTF_KEYUP } else { 0 },
                    time: 0,
                    dwExtraInfo: INJECT_MAGIC,
                },
            },
        }
    }

    /// 只移动，不改尺寸、不改层级、不抢焦点。
    pub fn move_window(hwnd: isize, x: i32, y: i32) {
        unsafe {
            SetWindowPos(
                hwnd as HWND,
                std::ptr::null_mut(),
                x,
                y,
                0,
                0,
                SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE,
            )
        };
    }

    // -----------------------------------------------------------------------
    // 剪贴板（抓选中内容用）
    // -----------------------------------------------------------------------
    // 格式号定义在模块顶层（`super::CF_*`），`selection::detect()` 也要用。

    use super::{CF_BITMAP, CF_DIB, CF_DIBV5, CF_HDROP, CF_TEXT, CF_UNICODETEXT};

    /// 查一个自定义格式的名字（"PNG" 这类没有固定编号，编号由系统发）。
    fn registered_format(name: &str) -> u32 {
        super::registered_format(name)
    }

    /// 剪贴板里现在有哪些格式号（排查「类型认错了」用）。
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn clipboard_formats() -> Vec<u32> {
        let mut formats = Vec::new();
        unsafe {
            if !open_clipboard() {
                return formats;
            }
            let mut format = EnumClipboardFormats(0);
            while format != 0 {
                formats.push(format);
                format = EnumClipboardFormats(format);
            }
            CloseClipboard();
        }
        formats
    }

    /// 剪贴板里有没有「文件列表」。
    pub fn clipboard_has_files() -> bool {
        unsafe { IsClipboardFormatAvailable(CF_HDROP) != 0 }
    }

    /// 剪贴板里有没有图片（位图，或浏览器 / 截图工具塞的 PNG）。
    ///
    /// 注意顺序：`CF_DIB` 在「复制图片链接」时也可能出现，所以调用方要**先看文件列表**，
    /// 再看图片，最后才看文本 —— 见 `selection::capture()`。
    pub fn clipboard_has_image() -> bool {
        let formats = [CF_DIB, CF_DIBV5, CF_BITMAP];
        if formats
            .iter()
            .any(|format| unsafe { IsClipboardFormatAvailable(*format) != 0 })
        {
            return true;
        }
        matches!(registered_format("PNG"), id if id != 0
            && unsafe { IsClipboardFormatAvailable(id) != 0 })
    }

    /// 剪贴板里的文件路径（`CF_HDROP`）。
    pub fn read_clipboard_files() -> Vec<String> {
        let bytes = read_format_bytes(CF_HDROP);
        match bytes {
            Some(bytes) => super::parse_dropfiles(&bytes),
            None => Vec::new(),
        }
    }

    /// 剪贴板里那张图的宽高（DIB 读不到就试 PNG）。
    pub fn clipboard_image_size() -> Option<(u32, u32)> {
        if let Some(bytes) = read_format_bytes(CF_DIB).or_else(|| read_format_bytes(CF_DIBV5)) {
            if let Some(size) = super::parse_dib_size(&bytes) {
                return Some(size);
            }
        }
        let png = registered_format("PNG");
        if png != 0 {
            if let Some(bytes) = read_format_bytes(png) {
                return super::parse_png_size(&bytes);
            }
        }
        None
    }

    /// 单独打开剪贴板读一个格式的字节（`format_bytes` 要求外面已经 Open 过）。
    fn read_format_bytes(format: u32) -> Option<Vec<u8>> {
        unsafe {
            if !open_clipboard() {
                return None;
            }
            let bytes = format_bytes(format);
            CloseClipboard();
            bytes
        }
    }

    /// 打开剪贴板；被别的进程占着就等一下再试。
    ///
    /// 剪贴板是**全局独占**的，而 Explorer 复制文件之后还会在剪贴板里挂几个
    /// 「延迟渲染」的格式，这时候 `OpenClipboard` 失败一次很常见。
    /// 只试一次的话，抓到的内容就被误判成「没选中」，菜单也不筛选了。
    fn open_clipboard() -> bool {
        for attempt in 0..8 {
            if attempt > 0 {
                std::thread::sleep(std::time::Duration::from_millis(6));
            }
            if unsafe { OpenClipboard(std::ptr::null_mut()) } != 0 {
                return true;
            }
        }
        false
    }

    /// 剪贴板的「版本号」：任何一次写入都会让它 +1。
    ///
    /// 判断「Ctrl+C 到底有没有拷出东西」就看它变没变 —— 比轮询内容可靠得多。
    pub fn clipboard_sequence() -> u32 {
        unsafe { GetClipboardSequenceNumber() }
    }

    /// 这个格式的句柄是不是一块全局内存（能 GlobalLock 读字节）。
    ///
    /// 位图 / 元文件 / 调色板那几种是 GDI 句柄，硬读会崩，跳过。
    /// 常见应用复制的文本 / HTML / RTF / PNG 都是内存块，够用了。
    fn is_memory_format(format: u32) -> bool {
        !matches!(format, 2 | 3 | 9 | 14) && !(0x80..=0x8f).contains(&format)
    }

    fn format_bytes(format: u32) -> Option<Vec<u8>> {
        unsafe {
            let handle = GetClipboardData(format);
            if handle.is_null() {
                return None;
            }
            let size = GlobalSize(handle);
            if size == 0 {
                return None;
            }
            let ptr = GlobalLock(handle) as *const u8;
            if ptr.is_null() {
                return None;
            }
            let bytes = std::slice::from_raw_parts(ptr, size).to_vec();
            GlobalUnlock(handle);
            Some(bytes)
        }
    }

    /// 把剪贴板里所有「内存块格式」都拷一份出来（调用方记得之后 `restore_clipboard`）。
    ///
    /// 顺带记下**全部**格式号：位图句柄那几种读不了字节，但「有没有」是判定类型的依据。
    pub fn snapshot_clipboard() -> Option<super::ClipboardBackup> {
        let mut entries = Vec::new();
        let mut formats = Vec::new();
        unsafe {
            if !open_clipboard() {
                return None;
            }
            let mut format = EnumClipboardFormats(0);
            while format != 0 {
                formats.push(format);
                if is_memory_format(format) {
                    if let Some(bytes) = format_bytes(format) {
                        entries.push((format, bytes));
                    }
                }
                format = EnumClipboardFormats(format);
            }
            CloseClipboard();
        }
        Some(super::ClipboardBackup { entries, formats })
    }

    /// 按快照把剪贴板放回去（先清空，再把每种格式原样写回）。
    pub fn restore_clipboard(backup: &super::ClipboardBackup) {
        unsafe {
            if !open_clipboard() {
                return;
            }
            EmptyClipboard();
            for (format, bytes) in &backup.entries {
                let memory = GlobalAlloc(GMEM_MOVEABLE, bytes.len());
                if memory.is_null() {
                    continue;
                }
                let ptr = GlobalLock(memory) as *mut u8;
                if ptr.is_null() {
                    continue;
                }
                std::ptr::copy_nonoverlapping(bytes.as_ptr(), ptr, bytes.len());
                GlobalUnlock(memory);
                // SetClipboardData 成功后内存归系统所有，不能再自己释放
                SetClipboardData(*format, memory as HANDLE);
            }
            CloseClipboard();
        }
    }

    /// 剪贴板里的文本（优先 Unicode，没有就看 ANSI）。
    pub fn read_clipboard_text() -> Option<String> {
        unsafe {
            if !open_clipboard() {
                return None;
            }
            let mut text = None;
            let handle = GetClipboardData(CF_UNICODETEXT);
            if !handle.is_null() {
                let ptr = GlobalLock(handle);
                if !ptr.is_null() {
                    let units = ptr as *const u16;
                    let mut len = 0usize;
                    while *units.add(len) != 0 {
                        len += 1;
                    }
                    text = Some(String::from_utf16_lossy(std::slice::from_raw_parts(
                        units, len,
                    )));
                    GlobalUnlock(handle);
                }
            }
            if text.is_none() {
                let handle = GetClipboardData(CF_TEXT);
                if !handle.is_null() {
                    let ptr = GlobalLock(handle);
                    if !ptr.is_null() {
                        let bytes = ptr as *const u8;
                        let mut len = 0usize;
                        while *bytes.add(len) != 0 {
                            len += 1;
                        }
                        text = Some(
                            String::from_utf8_lossy(std::slice::from_raw_parts(bytes, len))
                                .to_string(),
                        );
                        GlobalUnlock(handle);
                    }
                }
            }
            CloseClipboard();
            text
        }
    }

    /// 往剪贴板写一段文本（菜单第一项「复制选中内容」用它）。
    pub fn write_clipboard_text(text: &str) {
        let units: Vec<u16> = text.encode_utf16().chain(std::iter::once(0)).collect();
        unsafe {
            if !open_clipboard() {
                return;
            }
            EmptyClipboard();
            let size = std::mem::size_of_val(units.as_slice());
            let memory = GlobalAlloc(GMEM_MOVEABLE, size);
            if !memory.is_null() {
                let ptr = GlobalLock(memory) as *mut u16;
                if !ptr.is_null() {
                    std::ptr::copy_nonoverlapping(units.as_ptr(), ptr, units.len());
                    GlobalUnlock(memory);
                    SetClipboardData(CF_UNICODETEXT, memory as HANDLE);
                }
            }
            CloseClipboard();
        }
    }

    /// 物理上还压着的修饰键：`(探测用的虚拟键, 注入 keyup 时用的虚拟键, 能不能顶开)`。
    ///
    /// 左右分开列，才能只给真正按着的那一个发 keyup（左右混着发虽然也能清状态，
    /// 但会让「另一侧真的按着」的键莫名其妙松开）。
    ///
    /// Win 键**不能**顶开：外壳程序看到一条 Win keyup 就会把开始菜单弹出来，
    /// 焦点、前台全被抢走，比抓不到选中内容还糟。所以 Win 只能等用户自己松手。
    const MODIFIER_KEYS: [(i32, u16, bool); 8] = [
        (0xA2, 0xA2, true),  // LCONTROL
        (0xA3, 0xA3, true),  // RCONTROL
        (0xA0, 0xA0, true),  // LSHIFT
        (0xA1, 0xA1, true),  // RSHIFT
        (0xA4, 0xA4, true),  // LMENU
        (0xA5, 0xA5, true),  // RMENU
        (0x5B, 0x5B, false), // LWIN
        (0x5C, 0x5C, false), // RWIN
    ];

    /// 现在有没有修饰键还压着。
    fn modifiers_down() -> bool {
        use windows_sys::Win32::UI::Input::KeyboardAndMouse::GetAsyncKeyState;
        MODIFIER_KEYS
            .iter()
            .any(|(probe, _, _)| unsafe { (GetAsyncKeyState(*probe) as u16 & 0x8000) != 0 })
    }

    /// 等用户把修饰键松开（最多 `max_ms` 毫秒）；返回是否已经全松开。
    ///
    /// 全局热键是 Ctrl+Alt+M：按下的那一瞬间 Alt 还压着，这时候注入 Ctrl+C 会变成
    /// Ctrl+Alt+C —— 目标程序根本不认。所以先等物理键放开再发。
    pub fn wait_modifiers_released(max_ms: u64) -> bool {
        let deadline = std::time::Instant::now() + std::time::Duration::from_millis(max_ms);
        loop {
            if !modifiers_down() {
                return true;
            }
            if std::time::Instant::now() >= deadline {
                return false;
            }
            std::thread::sleep(std::time::Duration::from_millis(4));
        }
    }

    /// Win 键还按着吗（这种只能等，见 `MODIFIER_KEYS` 的说明）。
    pub fn win_key_down() -> bool {
        use windows_sys::Win32::UI::Input::KeyboardAndMouse::GetAsyncKeyState;
        MODIFIER_KEYS
            .iter()
            .filter(|(_, _, can_release)| !can_release)
            .any(|(probe, _, _)| unsafe { (GetAsyncKeyState(*probe) as u16 & 0x8000) != 0 })
    }

    /// 把还压着的 Ctrl / Alt / Shift「顶开」：给每一个按下的键注入一条 keyup。
    ///
    /// 用户按住热键不松手时（Ctrl+Alt+M 按着不放很常见），干等是等不完的 ——
    /// 等满预算之后还得在 Alt 压着的状态下发键，目标程序收到的是 Ctrl+Alt+C，
    /// 复制不了。注入 keyup 之后系统认为这些修饰键已经松开，随后的 Ctrl+C 才是
    /// 干净的三键；用户真正松手时那条 keyup 就是多余的，没有副作用。
    /// 只发 keyup、不发 keydown —— 不能替用户「按住」任何键。
    pub fn release_modifiers() {
        use windows_sys::Win32::UI::Input::KeyboardAndMouse::{GetAsyncKeyState, SendInput, INPUT};
        let events: Vec<INPUT> = MODIFIER_KEYS
            .iter()
            .filter(|(probe, _, can_release)| {
                *can_release && unsafe { (GetAsyncKeyState(*probe) as u16 & 0x8000) != 0 }
            })
            .map(|(_, vk, _)| key_input(*vk, true))
            .collect();
        if events.is_empty() {
            return;
        }
        unsafe {
            SendInput(
                events.len() as u32,
                events.as_ptr(),
                std::mem::size_of::<INPUT>() as i32,
            );
        }
    }

    // -----------------------------------------------------------------------
    // 低层键盘钩子（热字符串用）
    // -----------------------------------------------------------------------

    /// 钩子回调：剥出按键信息 → 交给 sink → 原样放行（吞不吞由 sink 决定）。
    ///
    /// 这里**每个按键都会走一趟**，所以只做内存操作：谁来处理、处理成什么样
    /// 全在 `hotstring` / `hotkey` 里，这里连字符串都不碰。慢一毫秒用户就能感觉打字变粘。
    ///
    /// 顺序是定死的：**热键那一关先问**（它要抢在热字符串前面，
    /// 否则 `Ctrl+Alt+1` 这种组合会先被热字符串当成打字记进缓冲区），
    /// 它不要了才轮到热字符串。
    /// 小键盘上的键在 **NumLock 关**时发的是方向键 / 编辑键的虚拟码
    /// （Numpad2 发 `VK_DOWN`，Numpad4 发 `VK_LEFT` …），extended 位为 0；
    /// 真正的方向键 extended 位是 1。
    ///
    /// 不归一的话，「把小键盘 2 设成快捷键」会连方向键「下」一起吞掉
    /// （用户报的：设完 numpad2，方向键下就失效了）。
    /// 这里统一换成小键盘自己的码（0x60..），和 `Num2` 这类键名对上。
    /// 小键盘键在 **NumLock 关**时发的是方向键 / 编辑键的虚拟码（Numpad2 发 VK_DOWN…），
    /// extended 位为 0；真正的方向键 extended 位是 1。
    ///
    /// 换算成小键盘自己的码（0x60..）。NumLock **开**时系统本来就是 0x60..。
    fn numpad_base(vk: u16, extended: bool) -> Option<u16> {
        if extended {
            return None;
        }
        let base = match vk {
            0x60..=0x6F => vk, // 本来就是小键盘码（NumLock 开）
            0x2D => 0x60,      // Ins    -> Numpad0
            0x23 => 0x61,      // End    -> Numpad1
            0x28 => 0x62,      // Down   -> Numpad2
            0x22 => 0x63,      // PgDn   -> Numpad3
            0x25 => 0x64,      // Left   -> Numpad4
            0x0C => 0x65,      // Clear  -> Numpad5
            0x27 => 0x66,      // Right  -> Numpad6
            0x24 => 0x67,      // Home   -> Numpad7
            0x26 => 0x68,      // Up     -> Numpad8
            0x21 => 0x69,      // PgUp   -> Numpad9
            0x2E => 0x6E,      // Del    -> NumpadDel
            _ => return None,
        };
        Some(base)
    }

    /// 归一化后的键码。
    ///
    /// **NumLock 开 / 关当成两套独立的键**（和 AHK 一致）：
    /// - 开：`0x60..`（`Numpad2`）
    /// - 关：`0x160..`（`NumpadDown`）
    ///
    /// 用户要的是「关着设的键，开着就不该触发，反之亦然」。
    fn canonical_key(vk: u16, extended: bool) -> u16 {
        let Some(base) = numpad_base(vk, extended) else {
            return vk;
        };
        // 除号/乘号/加减这些没有 ON/OFF 两套，保持原码
        if !matches!(base, 0x60..=0x69 | 0x6E) {
            return base;
        }
        if numlock_on() {
            base
        } else {
            base + 0x100
        }
    }


    unsafe extern "system" fn keyboard_proc(code: i32, wparam: usize, lparam: isize) -> isize {
        use windows_sys::Win32::UI::Input::KeyboardAndMouse::GetAsyncKeyState;
        const VK_SHIFT: i32 = 0x10;
        if code >= 0 {
            let info = &*(lparam as *const KBDLLHOOKSTRUCT);
            // 自己注入的（删触发词 / 打替换文本 / 发送按键）：直接放行，不记录也不拦。
            let mine = info.dwExtraInfo == INJECT_MAGIC;
            if !mine {
                let message = wparam as u32;
                // 小键盘键归一化（NumLock 关时它也发方向键的码，extended=0）
                let extended = info.flags & 0x01 != 0;
                let raw_vk = info.vkCode as u16;
                let canon = canonical_key(raw_vk, extended);
                // 这几颗键（方向键 / 小键盘）默认就记一行：用户分辨不出时看日志最快
                if matches!(raw_vk, 0x24..=0x28 | 0x21..=0x23 | 0x2D | 0x2E | 0x60..=0x69 | 0x6E)
                {
                    crate::runlog::note(&format!(
                        "[key] raw={raw_vk:#04x} ext={extended} -> canon={canon:#04x} down={}",
                        message == WM_KEYDOWN || message == WM_SYSKEYDOWN
                    ));
                }
                let key = RawKey {
                    vk: canon,
                    down: message == WM_KEYDOWN || message == WM_SYSKEYDOWN,
                    shift: (GetAsyncKeyState(VK_SHIFT) as u16 & 0x8000) != 0,
                };
                // 1) 全局热键：命中就吞掉，这也就是「覆盖别的程序的热键」的来源
                let taken = KEY_GATE
                    .lock()
                    .ok()
                    .and_then(|slot| slot.as_ref().map(|gate| gate(key)))
                    .unwrap_or(false);
                if taken {
                    // **含 Win 的组合**：我们把反引号这类键吞掉了，系统就没看见
                    // "Win 期间按过别的键"，于是松开 Win 时当成"单击 Win"
                    // → 先弹开始菜单（用户反馈的 LWin+` 现象）。
                    // 这里注入一个无人使用的 VK_NONAME，让系统知道这次不是单击 Win。
                    let win_down = (GetAsyncKeyState(0x5B) as u16 & 0x8000) != 0
                        || (GetAsyncKeyState(0x5C) as u16 & 0x8000) != 0;
                    if win_down {
                        mask_win_combo();
                    }
                    return 1;
                }
                // 2) 热字符串
                let swallow = KEY_SINKS
                    .lock()
                    .map(|sinks| sinks.iter().any(|sink| sink(key)))
                    .unwrap_or(false);
                if swallow {
                    return 1;
                }
            }
        }
        CallNextHookEx(std::ptr::null_mut(), code, wparam, lparam)
    }

    /// 注入一个"无名键"（VK_NONAME）：告诉系统「Win 期间还按了别的键」，
    /// 免得松开 Win 时被当成单击 Win 去开开始菜单。
    unsafe fn mask_win_combo() {
        use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
            keybd_event, KEYEVENTF_KEYUP,
        };
        const VK_NONAME: u8 = 0xFC;
        keybd_event(VK_NONAME, 0, 0, INJECT_MAGIC);
        keybd_event(VK_NONAME, 0, KEYEVENTF_KEYUP, INJECT_MAGIC);
    }

    /// 注入一次 CapsLock 的按下+抬起（带 `INJECT_MAGIC`，自己的钩子会直接放行）。
    ///
    /// 用在 `CapsLock+J` 这种前缀热键命中时：按下 CapsLock 时系统已经切换过一次
    /// （灯亮），热键一触发再翻一次把状态撤回（灯灭），组合键就不会切换大小写；
    /// 单按 CapsLock 时没人调用它，切换保留（AHK 的 `CapsLock & J` 语义）。
    pub fn toggle_caps_lock_injected() {
        use windows_sys::Win32::UI::Input::KeyboardAndMouse::{keybd_event, KEYEVENTF_KEYUP};
        const VK_CAPITAL: u8 = 0x14;
        const SCAN_CAPITAL: u8 = 0x3A;
        unsafe {
            keybd_event(VK_CAPITAL, SCAN_CAPITAL, 0, INJECT_MAGIC);
            keybd_event(VK_CAPITAL, SCAN_CAPITAL, KEYEVENTF_KEYUP, INJECT_MAGIC);
        }
    }

    /// 鼠标按下 / 滚轮：热字符串的缓冲区该清掉了（光标可能已经挪到别处）。
    ///
    /// 只装一份、只处理「按下」这几种消息；鼠标移动一律直接放行（那是每秒上百次的东西）。
    unsafe extern "system" fn mouse_proc(code: i32, wparam: usize, lparam: isize) -> isize {
        const WM_LBUTTONDOWN: u32 = 0x0201;
        const WM_LBUTTONUP: u32 = 0x0202;
        const WM_RBUTTONDOWN: u32 = 0x0204;
        const WM_RBUTTONUP: u32 = 0x0205;
        const WM_MBUTTONDOWN: u32 = 0x0207;
        const WM_MBUTTONUP: u32 = 0x0208;
        const WM_MOUSEWHEEL: u32 = 0x020A;
        const WM_XBUTTONDOWN: u32 = 0x020B;
        const WM_XBUTTONUP: u32 = 0x020C;
        if code >= 0 {
            let message = wparam as u32;
            // **自己记鼠标按键状态**：`GetAsyncKeyState` 在钩子回调里有时拿不到
            // 最新状态（右键按下后马上问，还可能是「没按」），双键组合
            // `RButton+A` 就永远匹配不上（用户实测）。
            if let (true, WM_LBUTTONDOWN..=WM_XBUTTONUP) = (true, message) {
                let info = &*(lparam as *const MSLLHOOKSTRUCT);
                // 抬起：这条组合用掉了 → 吞掉这次 up（目标程序收不到「右键松开」，
                // 也就不会弹它自己的右键菜单）。没用上就正常放行。
                let is_up = matches!(
                    message,
                    WM_LBUTTONUP | WM_RBUTTONUP | WM_MBUTTONUP | WM_XBUTTONUP
                );
                // **先把位图更新掉，再决定吞不吞**：以前吞掉 up 时提前 return，
                // 位图里的「右键按着」就永远清不掉（`RButton+X Up` 因此判不出第一颗）。
                let bit_now = match message {
                    WM_LBUTTONDOWN | WM_LBUTTONUP => 1u8,
                    WM_RBUTTONDOWN | WM_RBUTTONUP => 2u8,
                    WM_MBUTTONDOWN | WM_MBUTTONUP => 4u8,
                    WM_XBUTTONDOWN | WM_XBUTTONUP => match (info.mouseData >> 16) as u16 {
                        1 => 8u8,
                        _ => 16u8,
                    },
                    _ => 0u8,
                };
                if bit_now != 0 {
                    let mut now = MOUSE_BITS.load(std::sync::atomic::Ordering::Relaxed);
                    now = if is_up { now & !bit_now } else { now | bit_now };
                    MOUSE_BITS.store(now, std::sync::atomic::Ordering::Relaxed);
                }
                if is_up {
                    let up_bit = match message {
                        WM_LBUTTONUP => 1u8,
                        WM_RBUTTONUP => 2u8,
                        WM_MBUTTONUP => 4u8,
                        WM_XBUTTONUP => match (info.mouseData >> 16) as u16 {
                            1 => 8u8,
                            _ => 16u8,
                        },
                        _ => 0u8,
                    };
                    if up_bit != 0 {
                        let used = MOUSE_USED
                            .fetch_and(!up_bit, std::sync::atomic::Ordering::Relaxed)
                            & up_bit
                            != 0;
                        let armed = MOUSE_ARMED
                            .fetch_and(!up_bit, std::sync::atomic::Ordering::Relaxed)
                            & up_bit
                            != 0;
                        let plain = MOUSE_ARMED_PLAIN
                            .fetch_and(!up_bit, std::sync::atomic::Ordering::Relaxed)
                            & up_bit
                            != 0;
                        // 按下时被我们吞了（因为它在等 `右键+X` 这种组合）：
                        // - 组合用掉了 → up 也吞，目标程序一次都收不到（不会「按着不放」）
                        // - 组合没用上 → 把这次点击**补发**回去，单按右键照旧弹它自己的菜单
                        // 组合的第一颗在按下时就被吞了（`armed`）：up 也跟着吞，
                        // 目标程序一次都收不到（否则它会认为键一直按着、或者弹自己的菜单）。
                        // 组合用掉了（`used`）同样吞。
                        // 组合没用上（只按了右键、没按第二颗）：补发一次真实点击，
                        // 单按右键照旧弹它自己的菜单 —— 否则「配了 RButton+1 之后
                        // 右键就废了」。用上了就整颗吞掉。
                        // 单独绑了动作（`XButton2` 弹菜单）：不补发点击 ——
                        // 由 hotkey 的短窗口去执行那条绑定。
                        if armed && !used && !plain {
                            replay_mouse_click(up_bit);
                        }
                        // 这颗键还单绑着动作（`XButton2` 弹菜单）：抬起这一刻补执行它
                        if plain && !used {
                            crate::hotkey::fire_pending_plain();
                        }
                        if used || armed {
                            return 1;
                        }
                    }
                }
            }
            if matches!(
                message,
                WM_LBUTTONDOWN
                    | WM_RBUTTONDOWN
                    | WM_MBUTTONDOWN
                    | WM_XBUTTONDOWN
                    | WM_MOUSEWHEEL
            ) {
                let info = &*(lparam as *const MSLLHOOKSTRUCT);
                let my_injection = info.dwExtraInfo == INJECT_MAGIC;
                // 滚轮的方向在 mouseData 的高 16 位（有符号）
                let wheel = if message == WM_MOUSEWHEEL {
                    ((info.mouseData >> 16) as u16 as i16) as i32
                } else {
                    0
                };
                let button = match message {
                    WM_LBUTTONDOWN => Some(MouseKind::Left),
                    WM_RBUTTONDOWN => Some(MouseKind::Right),
                    WM_MBUTTONDOWN => Some(MouseKind::Middle),
                    // 侧键：mouseData 的高 16 位 1 = X1，2 = X2
                    WM_XBUTTONDOWN => match (info.mouseData >> 16) as u16 {
                        1 => Some(MouseKind::X1),
                        2 => Some(MouseKind::X2),
                        _ => None,
                    },
                    _ => None,
                };
                if !my_injection {
                    // 先给 OSD 这类「悬浮窗要滚轮」的回调：吃掉就到此为止，
                    // 不再当热键、也不让前景程序跟着滚
                    let sinks: Vec<_> = MOUSE_SINKS
                        .lock()
                        .map(|list| list.clone())
                        .unwrap_or_default();
                    for sink in sinks {
                        if sink(RawMouse { button, wheel }) {
                            return 1;
                        }
                    }
                }
                // 全局热键可以先要（「鼠标侧键也当快捷键」就是靠这一关）
                if !my_injection {
                    let taken = MOUSE_GATE
                        .lock()
                        .ok()
                        .and_then(|slot| slot.as_ref().map(|gate| gate(RawMouse { button, wheel })))
                        .unwrap_or(false);
                    if taken {
                        return 1;
                    }
                }
                if button.is_some() {
                    // 「点了一下鼠标」的计数器：菜单靠它判断「点在菜单外面了」。
                    // 钩子比轮询可靠 —— 一次很快的点击（按下到抬起不到 60ms）
                    // 用 `GetAsyncKeyState` 是捞不到的。
                    CLICK_TICK.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                }
                if let Ok(slot) = POINTER_SINK.lock() {
                    if let Some(sink) = slot.as_ref() {
                        sink();
                    }
                }
            }
        }
        CallNextHookEx(std::ptr::null_mut(), code, wparam, lparam)
    }

    /// 装全局低层键盘 / 鼠标钩子（幂等：已经装过就直接返回 `true`）。
    ///
    /// 低层钩子的回调是在**装钩子的那个线程**上被调用的，所以这个线程必须一直跑
    /// 消息循环 —— 钩子装好之后线程就留在那条 `GetMessageW` 上，直到进程退出。
    pub fn ensure_input_hooks() -> bool {
        if HOOK_READY.load(std::sync::atomic::Ordering::SeqCst) {
            return true;
        }
        let (tx, rx) = std::sync::mpsc::channel::<bool>();
        let spawned = std::thread::Builder::new()
            .name("runany-keyboard-hook".to_string())
            .spawn(move || unsafe {
                let hook =
                    SetWindowsHookExW(WH_KEYBOARD_LL, Some(keyboard_proc), std::ptr::null_mut(), 0);
                if hook.is_null() {
                    let _ = tx.send(false);
                    return;
                }
                // 鼠标钩子装不上不影响键盘（只是「侧键当热键」这种用不了）
                let mouse = SetWindowsHookExW(WH_MOUSE_LL, Some(mouse_proc), std::ptr::null_mut(), 0);
                HOOK_READY.store(true, std::sync::atomic::Ordering::SeqCst);
                let _ = tx.send(true);
                let mut message: MSG = std::mem::zeroed();
                while GetMessageW(&mut message, std::ptr::null_mut(), 0, 0) > 0 {
                    TranslateMessage(&message);
                    DispatchMessageW(&message);
                }
                UnhookWindowsHookEx(hook);
                if !mouse.is_null() {
                    UnhookWindowsHookEx(mouse);
                }
            });
        if spawned.is_err() {
            return false;
        }
        rx.recv_timeout(std::time::Duration::from_millis(1500))
            .unwrap_or(false)
    }

    /// 热键那一关：返回 `true` = 这个键我要了（钩子吞掉它）。
    ///
    /// 单独一格（不是混在 `KEY_SINKS` 里）是因为它必须**第一个**问：
    /// 一旦热字符串先把 `Ctrl+Alt+1` 记进缓冲区，热键再吞就已经晚了。
    pub fn set_key_gate(gate: Box<dyn Fn(RawKey) -> bool + Send + Sync>) -> bool {
        if let Ok(mut slot) = KEY_GATE.lock() {
            *slot = Some(std::sync::Arc::from(gate));
        }
        ensure_input_hooks()
    }

    /// 鼠标那一关（侧键 / 中键 / 滚轮当热键）。
    pub fn set_mouse_gate(gate: Box<dyn Fn(RawMouse) -> bool + Send + Sync>) -> bool {
        if let Ok(mut slot) = MOUSE_GATE.lock() {
            *slot = Some(std::sync::Arc::from(gate));
        }
        ensure_input_hooks()
    }

    /// 再挂一条鼠标回调（滚轮调音量 / 亮度的 OSD 用；返回 `true` = 吃掉）。
    pub fn add_mouse_sink(sink: Box<dyn Fn(RawMouse) -> bool + Send + Sync>) -> bool {
        if let Ok(mut sinks) = MOUSE_SINKS.lock() {
            sinks.push(std::sync::Arc::from(sink));
        }
        ensure_input_hooks()
    }

    /// 再挂一条键盘回调（热字符串用；返回 `true` 表示这个键被吞了）。
    pub fn add_key_sink(sink: Box<dyn Fn(RawKey) -> bool + Send + Sync>) -> bool {
        if let Ok(mut sinks) = KEY_SINKS.lock() {
            sinks.push(std::sync::Arc::from(sink));
        }
        ensure_input_hooks()
    }

    /// 鼠标按下 / 滚轮时叫一下（热字符串拿它清缓冲）。
    pub fn add_pointer_sink(sink: Box<dyn Fn() + Send + Sync>) -> bool {
        if let Ok(mut slot) = POINTER_SINK.lock() {
            *slot = Some(std::sync::Arc::from(sink));
        }
        ensure_input_hooks()
    }

    /// 兼容旧调用（热字符串那一支）：键盘回调 + 鼠标回调一起挂。
    pub fn install_input_hooks(
        key: Box<dyn Fn(RawKey) -> bool + Send>,
        pointer: Box<dyn Fn() + Send>,
    ) -> bool {
        // 热字符串那一条回调是单线程造出来的 `Box<dyn Fn + Send>`：包一层锁转成
        // `Sync` 的（钩子线程是唯一调用方，这把锁实际永远不竞争）
        let key = std::sync::Mutex::new(key);
        let pointer = std::sync::Mutex::new(pointer);
        let added = add_key_sink(Box::new(move |raw| {
            key.lock().map(|f| f(raw)).unwrap_or(false)
        }));
        add_pointer_sink(Box::new(move || {
            if let Ok(f) = pointer.lock() {
                f();
            }
        }));
        added
    }

    /// 八颗修饰键**现在**是不是按着（左右分开）。
    ///
    /// 顺序：L/R Ctrl、L/R Shift、L/Alt、L/R Win。热键靠它区分「左 Alt+0」和
    /// 「右 Alt+0」—— `RegisterHotKey` 只有一颗 Ctrl，做不到这件事。
    pub fn modifier_state() -> [bool; 8] {
        use windows_sys::Win32::UI::Input::KeyboardAndMouse::GetAsyncKeyState;
        const VKS: [i32; 8] = [0xA2, 0xA3, 0xA0, 0xA1, 0xA4, 0xA5, 0x5B, 0x5C];
        let mut out = [false; 8];
        for (slot, vk) in out.iter_mut().zip(VKS) {
            *slot = unsafe { (GetAsyncKeyState(vk) as u16 & 0x8000) != 0 };
        }
        out
    }

    /// NumLock 现在是开着吗（小键盘面板按它决定那一片键叫什么）。
    pub fn numlock_on() -> bool {
        use windows_sys::Win32::UI::Input::KeyboardAndMouse::{GetKeyState, VK_NUMLOCK};
        unsafe { (GetKeyState(VK_NUMLOCK as i32) & 1) != 0 }
    }

    /// 替用户按一下 NumLock（真的拨系统的状态，和小键盘上那颗键一样）。
    pub fn press_numlock() {
        use windows_sys::Win32::UI::Input::KeyboardAndMouse::SendInput;
        const VK_NUMLOCK: u16 = 0x90;
        let events = [key_input(VK_NUMLOCK, false), key_input(VK_NUMLOCK, true)];
        unsafe {
            SendInput(
                events.len() as u32,
                events.as_ptr(),
                std::mem::size_of::<windows_sys::Win32::UI::Input::KeyboardAndMouse::INPUT>() as i32,
            );
        }
    }

    /// 往当前焦点窗口连发 `count` 个退格（删掉已经打出去的触发词）。
    pub fn send_backspaces(count: usize) {
        use windows_sys::Win32::UI::Input::KeyboardAndMouse::{SendInput, INPUT};
        const VK_BACK: u16 = 0x08;
        if count == 0 {
            return;
        }
        let mut events: Vec<INPUT> = Vec::with_capacity(count * 2);
        for _ in 0..count {
            events.push(key_input(VK_BACK, false));
            events.push(key_input(VK_BACK, true));
        }
        unsafe {
            SendInput(
                events.len() as u32,
                events.as_ptr(),
                std::mem::size_of::<INPUT>() as i32,
            );
        }
    }

    /// 补发一个虚拟键（热字符串吞掉 Tab / 回车之后要还给目标程序）。
    pub fn send_virtual_key(vk: u16) {
        use windows_sys::Win32::UI::Input::KeyboardAndMouse::{SendInput, INPUT};
        let events = [key_input(vk, false), key_input(vk, true)];
        unsafe {
            SendInput(
                events.len() as u32,
                events.as_ptr(),
                std::mem::size_of::<INPUT>() as i32,
            );
        }
    }

    /// 前台线程里那个「文字光标」的屏幕矩形 `(left, top, right, bottom)`（物理像素）。
    ///
    /// 热字符串提示可以贴在插入点旁边而不是鼠标旁边 —— 打字的时候手在键盘上，
    /// 眼睛在光标那儿。`GetGUIThreadInfo` 是唯一不注入就能问到光标位置的办法；
    /// 目标程序不支持（控制台、部分自绘控件）时 `hwndCaret` 是 0，返回 `None`。
    pub fn caret_rect() -> Option<(i32, i32, i32, i32)> {
        use windows_sys::Win32::UI::WindowsAndMessaging::{GetGUIThreadInfo, GUITHREADINFO};
        let hwnd = foreground_window() as HWND;
        if hwnd.is_null() {
            return None;
        }
        unsafe {
            // 注意：**线程 id 是返回值**，out 参数拿到的是进程 id。
            // 把进程 id 当线程 id 传下去，`GetGUIThreadInfo` 只会返回 0，
            // 于是「贴插入点」永远悄悄退回鼠标 —— 这个 bug 就这么藏了很久。
            let thread = GetWindowThreadProcessId(hwnd, std::ptr::null_mut());
            if thread == 0 {
                return None;
            }
            let mut info: GUITHREADINFO = std::mem::zeroed();
            info.cbSize = std::mem::size_of::<GUITHREADINFO>() as u32;
            let ok = GetGUIThreadInfo(thread, &mut info);
            if std::env::var_os("GPUI_MENU_DEBUG_HINT").is_some() {
                eprintln!(
                    "[caret] err={} size={} fg={hwnd:?} thread={thread} ok={ok} caret={:?} focus={:?} rc=({}, {}, {}, {})",
                    std::io::Error::last_os_error().raw_os_error().unwrap_or(0),
                    std::mem::size_of::<GUITHREADINFO>(),
                    info.hwndCaret,
                    info.hwndFocus,
                    info.rcCaret.left,
                    info.rcCaret.top,
                    info.rcCaret.right,
                    info.rcCaret.bottom
                );
            }
            if ok == 0 {
                return None;
            }
            if info.hwndCaret.is_null() {
                return None;
            }
            // rcCaret 是相对 hwndCaret 客户区的坐标，得加上窗口原点
            let mut origin = RECT {
                left: 0,
                top: 0,
                right: 0,
                bottom: 0,
            };
            if GetWindowRect(info.hwndCaret, &mut origin) == 0 {
                return None;
            }
            let caret = info.rcCaret;
            Some((
                origin.left + caret.left,
                origin.top + caret.top,
                origin.left + caret.right,
                origin.top + caret.bottom,
            ))
        }
    }

    /// 让窗口「鼠标穿透」：不接收任何点击、也不进 Alt+Tab。
    ///
    /// 热字符串的提示卡片就贴在鼠标旁边（偏移可以设成 0），
    /// 不穿透的话它会挡住用户在目标程序里的点击 —— 那比不提示还烦。
    pub fn make_click_through(hwnd: isize) {
        if hwnd == 0 {
            return;
        }
        set_click_through(hwnd, true);
    }

    /// 开/关鼠标穿透。
    ///
    /// 热字符串提示默认是穿透的（它贴在鼠标旁边，挡住点击很烦）；但用户也可以
    /// 让它「可以用鼠标点」—— 那就得把这个 ex-style 摘掉，不然点击会直接穿过卡片。
    /// `WS_EX_NOACTIVATE` 一直留着：点它也不抢前台，用户还在原来的程序里打字。
    pub fn set_click_through(hwnd: isize, on: bool) {
        if hwnd == 0 {
            return;
        }
        const WS_EX_TRANSPARENT: isize = 0x0000_0020;
        const WS_EX_TOOLWINDOW: isize = 0x0000_0080;
        const WS_EX_NOACTIVATE: isize = 0x0800_0000;
        unsafe {
            let hwnd = hwnd as HWND;
            let style = GetWindowLongPtrW(hwnd, GWL_EXSTYLE);
            let base = style | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE;
            let style = if on {
                base | WS_EX_TRANSPARENT
            } else {
                base & !WS_EX_TRANSPARENT
            };
            SetWindowLongPtrW(hwnd, GWL_EXSTYLE, style);
        }
    }

    /// 热键那一关（第一个问；返回 `true` = 吞掉）
    static KEY_GATE: std::sync::Mutex<Option<std::sync::Arc<dyn Fn(RawKey) -> bool + Send + Sync>>> =
        std::sync::Mutex::new(None);
    /// 鼠标那一关（侧键 / 中键 / 滚轮当热键）
    static MOUSE_GATE: std::sync::Mutex<Option<std::sync::Arc<dyn Fn(RawMouse) -> bool + Send + Sync>>> =
        std::sync::Mutex::new(None);
    /// 其它鼠标回调（OSD 滚轮调节等）。返回 `true` = 这条事件吃掉，不再往下传
    static MOUSE_SINKS: std::sync::Mutex<Vec<std::sync::Arc<dyn Fn(RawMouse) -> bool + Send + Sync>>> =
        std::sync::Mutex::new(Vec::new());
    /// 其它键盘回调（热字符串）。可以有多个，任何一个说「要」就吞
    static KEY_SINKS: std::sync::Mutex<Vec<std::sync::Arc<dyn Fn(RawKey) -> bool + Send + Sync>>> =
        std::sync::Mutex::new(Vec::new());
    /// 钩子装好了没有（装一次就够）
    static HOOK_READY: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    /// 鼠标按下 / 滚轮的回调（热字符串拿它清缓冲）
    static POINTER_SINK: std::sync::Mutex<Option<std::sync::Arc<dyn Fn() + Send + Sync>>> =
        std::sync::Mutex::new(None);

    /// 「鼠标被按下了几次」的计数器（钩子里 +1）。菜单的 watchdog 靠它发现
    /// 「用户点到菜单外面去了」—— 不管前台窗口有没有跟着变。
    static CLICK_TICK: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

    /// 到目前为止一共按下了几次鼠标键（左右中，不含滚轮）。
    pub fn click_tick() -> u64 {
        CLICK_TICK.load(std::sync::atomic::Ordering::Relaxed)
    }

    /// 前台窗口的输入法现在是不是**正在用中文模式组字**。
    ///
    /// 只问「输入法开着吗」（`ImmGetOpenStatus`）远远不够：中文 Windows 上
    /// 输入法常年挂着，用户按 Shift 切到英文后按键是**直接落到目标程序**的，
    /// 这时候要是也跳过，热字符串就变成「有时能用、有时不能用」——
    /// 坏的恰好是「输入法开着、但没在组字」这最常见的一种状态。
    ///
    /// 真正的判据是转换模式里的 `IME_CMODE_NATIVE`：中文模式置位，英文模式清零。
    pub fn ime_composing() -> bool {
        // 输入法的上下文通常挂在**拿到焦点的那个控件**上（浏览器、编辑器都是这样），
        // 挂在顶层窗口上时问顶层也行 —— 两个都试一遍，先焦点后前台。
        const IME_CMODE_NATIVE: u32 = 0x0001;
        let (foreground, focus) = input_target();
        for hwnd in [focus, foreground] {
            if let Some(mode) = ime_conversion_mode(hwnd) {
                if std::env::var_os("GPUI_MENU_DEBUG_IME").is_some() {
                    eprintln!("[ime] hwnd={hwnd:x} mode=0x{mode:04x}");
                }
                return (mode & IME_CMODE_NATIVE) != 0;
            }
        }
        false
    }

    /// 这个窗口**正在组字**吗（IME 里已经有未上屏的拼音/码表串）。
    ///
    /// 抄 QcClip 的 `has_ime_composition_for_hwnd`：`ImmGetContext` + `GCS_COMPSTR`，
    /// 长度 > 0 就是组字中。注意 `ImmGetContext` 是**线程绑定**的 —— 只能在我们自己
    /// 的窗口 / 自己的线程上问（这里正是 gpui 主线程处理按键的地方）。
    pub fn ime_composition_active(hwnd: isize) -> bool {
        use windows_sys::Win32::UI::Input::Ime::{
            ImmGetCompositionStringW, ImmGetContext, ImmReleaseContext, GCS_COMPSTR,
        };
        if hwnd == 0 {
            return false;
        }
        unsafe {
            let himc = ImmGetContext(hwnd as *mut core::ffi::c_void);
            if himc.is_null() {
                return false;
            }
            let len = ImmGetCompositionStringW(himc, GCS_COMPSTR, std::ptr::null_mut(), 0);
            ImmReleaseContext(hwnd as *mut core::ffi::c_void, himc);
            len > 0
        }
    }

    /// 这个窗口上的输入法现在是什么转换模式（`IME_CMODE_NATIVE` 置位 = 中文模式）。
    /// 问不出来（窗口没有输入法）时返回 `None`。
    ///
    /// 为什么不用 `ImmGetContext` + `ImmGetConversionStatus`：那套 API 是**线程绑定**的，
    /// 从别的线程（我们的键盘钩子线程）调用只会拿到空 context —— 于是「输入法在组字」
    /// 永远判不出来。`WM_IME_CONTROL` 走窗口消息，跨进程也能问到，AHK 也是这么干的。
    fn ime_conversion_mode(hwnd: isize) -> Option<u32> {
        use windows_sys::Win32::UI::WindowsAndMessaging::{
            SendMessageTimeoutW, SMTO_ABORTIFHUNG, SMTO_BLOCK,
        };
        /// `WM_IME_CONTROL`：给输入法窗口发控制消息
        const WM_IME_CONTROL: u32 = 0x0283;
        /// 取转换模式（返回值里 `IME_CMODE_NATIVE` 置位 = 中文模式）
        const IMC_GETCONVERSIONMODE: usize = 0x0001;
        if hwnd == 0 {
            return None;
        }
        // 消息要发给**输入法窗口**而不是控件本身（AHK 也是先 ImmGetDefaultIMEWnd）
        let ime = unsafe { windows_sys::Win32::UI::Input::Ime::ImmGetDefaultIMEWnd(hwnd as HWND) };
        if ime.is_null() {
            return None;
        }
        let mut result: usize = 0;
        // 20ms 上限 + ABORTIFHUNG：目标程序卡死时钩子也不能跟着卡
        let ok = unsafe {
            SendMessageTimeoutW(
                ime,
                WM_IME_CONTROL,
                IMC_GETCONVERSIONMODE,
                0,
                SMTO_ABORTIFHUNG | SMTO_BLOCK,
                20,
                &mut result,
            )
        };
        (ok != 0).then_some(result as u32)
    }

    /// 取消这个窗口上正在进行的输入法组字。
    ///
    /// 为什么需要：搜狗这类输入法在「拼音打了一半、焦点被点走」时不会自己收场 ——
    /// 候选窗留在屏幕上，键盘也还被它攥着，这时候按退格既不删字也没反应，
    /// 用户会以为程序卡死。在焦点离开输入框的那一刻主动告诉输入法「这段不要了」，
    /// 它就会把组字缓冲和候选窗一起收掉。
    ///
    /// `Imm*` 这一套是**线程绑定**的，所以只能在 UI 线程调（失焦回调就是）；
    /// 从钩子线程调会拿到空 context，什么也不会发生。
    pub fn cancel_ime_composition(hwnd: isize) {
        use windows_sys::Win32::UI::Input::Ime::{
            ImmGetContext, ImmNotifyIME, ImmReleaseContext, CPS_CANCEL, NI_COMPOSITIONSTR,
        };
        use windows_sys::Win32::System::Threading::{AttachThreadInput, GetCurrentThreadId};
        if hwnd == 0 {
            return;
        }
        unsafe {
            // `ImmGetContext` 只认**本线程**的输入上下文。目标程序在别的线程里，
            // 不 attach 过去拿到的是空 context —— 这一手以前悄悄失效，
            // 组字从来没被真正取消过，于是「先取消组字再退格」变成了「直接退格」，
            // 删的全是候选窗里的拼音，屏幕上的 `@win` 一个都没掉。
            let thread = GetWindowThreadProcessId(hwnd as HWND, std::ptr::null_mut());
            let me = GetCurrentThreadId();
            let attached = thread != 0 && thread != me && AttachThreadInput(me, thread, 1) != 0;
            let ctx = ImmGetContext(hwnd as HWND);
            if !ctx.is_null() {
                // 没有组字时发这个也没副作用
                ImmNotifyIME(ctx, NI_COMPOSITIONSTR, CPS_CANCEL, 0);
                ImmReleaseContext(hwnd as HWND, ctx);
            }
            if attached {
                AttachThreadInput(me, thread, 0);
            }
        }
    }

    /// 组字区里现在有几个字符（0 = 没在组字）。
    ///
    /// 取消组字是**异步**的：`ImmNotifyIME(CPS_CANCEL)` 发出去之后输入法还要
    /// 转一圈才真把组字窗收掉。这段空档里注入的文本会被它当成拼音吃掉，
    /// 所以要能问「现在还在不在组字」。
    pub fn ime_composition_len(hwnd: isize) -> usize {
        use windows_sys::Win32::UI::Input::Ime::{
            ImmGetCompositionStringW, ImmGetContext, ImmReleaseContext, GCS_COMPSTR,
        };
        use windows_sys::Win32::System::Threading::{AttachThreadInput, GetCurrentThreadId};
        if hwnd == 0 {
            return 0;
        }
        unsafe {
            let thread = GetWindowThreadProcessId(hwnd as HWND, std::ptr::null_mut());
            let me = GetCurrentThreadId();
            let attached = thread != 0 && thread != me && AttachThreadInput(me, thread, 1) != 0;
            let ctx = ImmGetContext(hwnd as HWND);
            let mut len = 0usize;
            if !ctx.is_null() {
                // 返回字节数（宽字符）：负数表示出错
                let bytes = ImmGetCompositionStringW(ctx, GCS_COMPSTR, std::ptr::null_mut(), 0);
                if bytes > 0 {
                    len = (bytes as usize) / 2;
                }
                ImmReleaseContext(hwnd as HWND, ctx);
            }
            if attached {
                AttachThreadInput(me, thread, 0);
            }
            len
        }
    }

    /// 把输入法的**组字窗 / 候选窗**挪到窗口客户区的 `(x, y)`（物理像素）。
    ///
    /// 为什么要自己设：gpui 只在 `WM_IME_STARTCOMPOSITION` 时上报一次光标位置，
    /// 搜狗这类输入法在组字过程中会复用同一个窗口、不再重新询问，
    /// 于是候选窗停在「上一次开始组字的地方」—— 表现就是「不在输入框旁边」。
    /// 每次组字内容更新都重新摆一次，位置就始终跟着光标走。
    pub fn place_ime(hwnd: isize, x: i32, y: i32) {
        use windows_sys::Win32::Foundation::POINT;
        use windows_sys::Win32::UI::Input::Ime::{
            ImmGetContext, ImmReleaseContext, ImmSetCandidateWindow, ImmSetCompositionWindow,
            CANDIDATEFORM, COMPOSITIONFORM, CFS_CANDIDATEPOS, CFS_POINT,
        };
        if hwnd == 0 {
            return;
        }
        unsafe {
            let ctx = ImmGetContext(hwnd as HWND);
            if ctx.is_null() {
                return;
            }
            let form = COMPOSITIONFORM {
                dwStyle: CFS_POINT,
                ptCurrentPos: POINT { x, y },
                rcArea: std::mem::zeroed(),
            };
            ImmSetCompositionWindow(ctx, &form);
            let candidate = CANDIDATEFORM {
                dwIndex: 0,
                dwStyle: CFS_CANDIDATEPOS,
                ptCurrentPos: POINT { x, y },
                rcArea: std::mem::zeroed(),
            };
            ImmSetCandidateWindow(ctx, &candidate);
            ImmReleaseContext(hwnd as HWND, ctx);
        }
    }

    /// 上面那个的 gpui 版：坐标是**逻辑像素**，内部按窗口缩放换成物理像素。
    ///
    /// `height` 是输入框高度：候选窗贴着光标下沿出来，所以要把 y 加上一行。
    pub fn place_ime_in(window: &gpui::Window, x: f32, y: f32, height: f32) {
        use raw_window_handle::{HasWindowHandle, RawWindowHandle};
        let Ok(handle) = HasWindowHandle::window_handle(window) else {
            return;
        };
        if let RawWindowHandle::Win32(win32) = handle.as_raw() {
            let scale = window.scale_factor();
            place_ime(
                win32.hwnd.get(),
                (x * scale) as i32,
                ((y + height) * scale) as i32,
            );
        }
    }

    /// 这扇窗口还活着吗（句柄可能已经被 GPUI 释放，不能盲用它）。
    pub fn window_alive(hwnd: isize) -> bool {
        use windows_sys::Win32::UI::WindowsAndMessaging::IsWindow;
        if hwnd == 0 {
            return false;
        }
        unsafe { IsWindow(hwnd as HWND) != 0 }
    }

    /// 发一条 `WM_CLOSE`：让窗口背后的框架自己走关闭流程。
    ///
    /// 比 `DestroyWindow` 安全得多 —— 直接销毁会让 GPUI 那边还记着一个死句柄，
    /// 之后任何一次「刷新所有窗口」都会崩（`RefCell already borrowed`）。
    pub fn post_close(hwnd: isize) {
        use windows_sys::Win32::UI::WindowsAndMessaging::{PostMessageW, WM_CLOSE};
        if hwnd == 0 {
            return;
        }
        unsafe {
            PostMessageW(hwnd as HWND, WM_CLOSE, 0, 0);
        }
    }

    /// 直接销毁一扇窗口（`remove_window` 失败时的兜底，免得留下关不掉的窗口）。
    pub fn destroy_window(hwnd: isize) {
        use windows_sys::Win32::UI::WindowsAndMessaging::DestroyWindow;
        if hwnd == 0 {
            return;
        }
        unsafe {
            DestroyWindow(hwnd as HWND);
        }
    }

    /// 从 gpui 的窗口直接拿原生 HWND（比「枚举前后差集」可靠得多）。
    pub fn hwnd_of(window: &gpui::Window) -> Option<isize> {
        use raw_window_handle::{HasWindowHandle, RawWindowHandle};
        let Ok(handle) = HasWindowHandle::window_handle(window) else {
            return None;
        };
        match handle.as_raw() {
            RawWindowHandle::Win32(win32) => Some(win32.hwnd.get()),
            _ => None,
        }
    }

    /// 取消 `window` 上正在进行的输入法组字（gpui 窗口 → 原生 HWND → 上面那个）。
    pub fn cancel_ime_composition_in(window: &gpui::Window) {
        use raw_window_handle::{HasWindowHandle, RawWindowHandle};
        // `Window` 自己也有个 `window_handle()`（返回 gpui 的 AnyWindowHandle），
        // 会挡住 trait 里的同名方法，所以这里显式按 trait 调
        let Ok(handle) = HasWindowHandle::window_handle(window) else {
            return;
        };
        if let RawWindowHandle::Win32(win32) = handle.as_raw() {
            cancel_ime_composition(win32.hwnd.get());
        }
    }

    /// 把窗口摆到指定位置和大小（半屏 / 居中这类内置动作要用）。
    pub fn set_window_bounds(hwnd: isize, x: i32, y: i32, width: i32, height: i32) {
        use windows_sys::Win32::UI::WindowsAndMessaging::SetWindowPos;
        unsafe {
            SetWindowPos(
                hwnd as HWND,
                std::ptr::null_mut(),
                x,
                y,
                width,
                height,
                SWP_NOZORDER | SWP_NOACTIVATE,
            );
        }
    }

    /// 最小化（`hide_window` 是 SW_HIDE，那是「藏起来」，不是最小化）。
    pub fn minimize_window(hwnd: isize) {
        use windows_sys::Win32::UI::WindowsAndMessaging::{ShowWindowAsync, SW_MINIMIZE};
        unsafe {
            ShowWindowAsync(hwnd as HWND, SW_MINIMIZE);
        }
    }

    /// 最大化 / 还原。
    /// 按 exe 文件名找进程号（不看窗口，托盘里活着的也算）。
    pub fn process_ids(exe: &str) -> Vec<u32> {
        use windows_sys::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE};
        use windows_sys::Win32::System::Diagnostics::ToolHelp::{
            CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W,
            TH32CS_SNAPPROCESS,
        };
        let mut out = Vec::new();
        let snapshot = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) };
        if snapshot == INVALID_HANDLE_VALUE {
            return out;
        }
        let mut entry: PROCESSENTRY32W = unsafe { std::mem::zeroed() };
        entry.dwSize = std::mem::size_of::<PROCESSENTRY32W>() as u32;
        let mut ok = unsafe { Process32FirstW(snapshot, &mut entry) } != 0;
        while ok {
            let len = entry
                .szExeFile
                .iter()
                .position(|unit| *unit == 0)
                .unwrap_or(entry.szExeFile.len());
            let name = String::from_utf16_lossy(&entry.szExeFile[..len]);
            if name.eq_ignore_ascii_case(exe) {
                out.push(entry.th32ProcessID);
            }
            ok = unsafe { Process32NextW(snapshot, &mut entry) } != 0;
        }
        unsafe { CloseHandle(snapshot) };
        out
    }

    /// 这些进程的顶层可见窗口（托盘程序可能一个都没有）。
    pub fn top_windows(pids: &[u32]) -> Vec<isize> {
        unsafe extern "system" fn collect(hwnd: HWND, lparam: LPARAM) -> BOOL {
            let (pids, out) = &mut *(lparam as *mut (&[u32], Vec<isize>));
            if unsafe { IsWindowVisible(hwnd) } == 0 {
                return 1;
            }
            // 工具窗口（托盘图标的隐藏窗、输入法候选之类）不算
            let style = unsafe { GetWindowLongPtrW(hwnd, GWL_EXSTYLE) } as u32;
            if style & 0x80 != 0 {
                return 1;
            }
            let mut pid = 0u32;
            unsafe { GetWindowThreadProcessId(hwnd, &mut pid) };
            if pids.contains(&pid) {
                out.push(hwnd as isize);
            }
            1
        }
        let mut pair: (&[u32], Vec<isize>) = (pids, Vec::new());
        unsafe {
            EnumWindows(Some(collect), &mut pair as *mut _ as LPARAM);
        }
        pair.1
    }

    /// 把窗口叫到前面；已经在前台就最小化（「激活 / 最小化窗口」那一个选项）。
    pub fn activate_or_minimize(hwnd: isize) {
        if hwnd == 0 {
            return;
        }
        let foreground = unsafe { GetForegroundWindow() as isize };
        if foreground == hwnd {
            unsafe { ShowWindowAsync(hwnd as HWND, SW_MINIMIZE) };
            return;
        }
        unsafe {
            if IsIconic(hwnd as HWND) != 0 {
                ShowWindowAsync(hwnd as HWND, SW_RESTORE);
            }
        }
        set_foreground(hwnd);
    }

    /// 好好地说一句「关掉」（发 WM_CLOSE，等于点了窗口右上角的 ✕）。
    pub fn close_window(hwnd: isize) {
        if hwnd != 0 {
            unsafe { PostMessageW(hwnd as HWND, WM_CLOSE, 0, 0) };
        }
    }

    /// 起一个程序：可以带管理员权限 / 工作目录 / 窗口状态。
    ///
    /// 走 `ShellExecuteW`：`runas` 只有它能要，工作目录也只有它能一句话带过去。
    pub fn launch_as(
        command: &str,
        as_admin: bool,
        dir: Option<&str>,
        window: &str,
    ) -> Result<(), String> {
        let (exe, args) = split_command(command);
        if exe.is_empty() {
            return Ok(());
        }
        let wide = |text: &str| -> Vec<u16> {
            text.encode_utf16().chain(std::iter::once(0)).collect()
        };
        let verb = wide(if as_admin { "runas" } else { "open" });
        let file = wide(&exe);
        let params = wide(&args);
        let dir = dir.map(wide);
        let show = match window {
            "min" => SW_SHOWMINIMIZED,
            "max" => SW_SHOWMAXIMIZED,
            _ => SW_SHOWNORMAL,
        };
        let result = unsafe {
            ShellExecuteW(
                std::ptr::null_mut(),
                verb.as_ptr(),
                file.as_ptr(),
                params.as_ptr(),
                dir.as_ref()
                    .map(|text| text.as_ptr())
                    .unwrap_or(std::ptr::null()),
                show,
            )
        };
        // ShellExecuteW 的返回值 <= 32 都是错误码（不是句柄）
        if result as isize <= 32 {
            return Err(if crate::i18n::is_english() {
                if as_admin {
                    format!("Failed to start {exe} as administrator (declined the prompt?)")
                } else {
                    format!("Failed to start {exe}")
                }
            } else if as_admin {
                format!("以管理员身份启动失败（{exe}）：可能是点了「否」")
            } else {
                format!("启动失败（{exe}）")
            });
        }
        Ok(())
    }

    /// 把一条命令行拆成「程序 + 参数」（程序可能带引号）。
    pub fn split_command(command: &str) -> (String, String) {
        let trimmed = command.trim();
        if let Some(rest) = trimmed.strip_prefix('"') {
            if let Some(end) = rest.find('"') {
                return (rest[..end].to_string(), rest[end + 1..].trim().to_string());
            }
        }
        match trimmed.split_once(' ') {
            Some((exe, args)) => (exe.to_string(), args.trim().to_string()),
            None => (trimmed.to_string(), String::new()),
        }
    }

    pub fn toggle_maximize(hwnd: isize) -> Result<(), String> {
        use windows_sys::Win32::UI::WindowsAndMessaging::{
            ShowWindowAsync, SW_MAXIMIZE, SW_RESTORE,
        };
        if hwnd == 0 {
            return Err("没有前台窗口".into());
        }
        let command = if is_maximized(hwnd) { SW_RESTORE } else { SW_MAXIMIZE };
        unsafe {
            ShowWindowAsync(hwnd as HWND, command);
        }
        Ok(())
    }

    /// 切换「总在最前」。
    /// 按模式设置置顶：`on` / `off` / `toggle`。返回设置之后是不是置顶。
    pub fn set_topmost(hwnd: isize, mode: &str) -> Result<bool, String> {
        use windows_sys::Win32::UI::WindowsAndMessaging::{
            GetWindowLongW, SetWindowPos, GWL_EXSTYLE, HWND_NOTOPMOST, HWND_TOPMOST, SWP_NOACTIVATE,
            SWP_NOMOVE, SWP_NOSIZE,
        };
        const WS_EX_TOPMOST: i32 = 0x0000_0008;
        if hwnd == 0 {
            return Err("没有前台窗口".into());
        }
        unsafe {
            let style = GetWindowLongW(hwnd as HWND, GWL_EXSTYLE);
            let now = style & WS_EX_TOPMOST != 0;
            let want = match mode.trim().to_ascii_lowercase().as_str() {
                "on" => true,
                "off" => false,
                _ => !now,
            };
            SetWindowPos(
                hwnd as HWND,
                if want { HWND_TOPMOST } else { HWND_NOTOPMOST },
                0,
                0,
                0,
                0,
                SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
            );
            Ok(want)
        }
    }

    /// 把 `#RRGGBB` / `RRGGBB` 解析成 (r, g, b)。
    pub fn parse_hex_color(text: &str) -> Option<(u8, u8, u8)> {
        let hex = text.trim().trim_start_matches('#');
        if hex.len() != 6 {
            return None;
        }
        let value = u32::from_str_radix(hex, 16).ok()?;
        Some((
            ((value >> 16) & 0xFF) as u8,
            ((value >> 8) & 0xFF) as u8,
            (value & 0xFF) as u8,
        ))
    }

    /// 给窗口设外边框的颜色和粗细（Windows 11 的 DWM 属性）。
    ///
    /// `color` 给 `None` = 去掉边框颜色（恢复系统默认）。粗细在 Win11 22H2+
    /// 才认，老系统上这一项会静默失败 —— 颜色能生效就够了。
    pub fn set_window_border(hwnd: isize, color: Option<(u8, u8, u8)>, thickness: u32) -> bool {
        if hwnd == 0 {
            return false;
        }
        const DWMWA_BORDER_COLOR: u32 = 34;
        const DWMWA_VISIBLE_FRAME_BORDER_THICKNESS: u32 = 37;
        const DWMWA_COLOR_NONE: u32 = 0xFFFF_FFFE;
        unsafe {
            // COLORREF 是 0x00BBGGRR（注意和 #RRGGBB 的字节序相反）
            let value: u32 = match color {
                Some((r, g, b)) => (b as u32) << 16 | (g as u32) << 8 | r as u32,
                None => DWMWA_COLOR_NONE,
            };
            let ok = DwmSetWindowAttribute(
                hwnd as HWND,
                DWMWA_BORDER_COLOR,
                &value as *const u32 as *const _,
                4,
            ) == 0;
            // 0 = 隐藏 Win11 的 1px 可见边框（DWMWA_COLOR_NONE 只是把颜色去掉，
            // 有些版本仍会画一条透明/默认色外框，两者一起设才干净）
            let width = thickness.min(12);
            let _ = DwmSetWindowAttribute(
                hwnd as HWND,
                DWMWA_VISIBLE_FRAME_BORDER_THICKNESS,
                &width as *const u32 as *const _,
                4,
            );
            ok
        }
    }

    pub fn toggle_topmost(hwnd: isize) -> Result<(), String> {
        use windows_sys::Win32::UI::WindowsAndMessaging::{
            GetWindowLongW, SetWindowPos, GWL_EXSTYLE, HWND_NOTOPMOST, HWND_TOPMOST, SWP_NOMOVE,
            SWP_NOSIZE,
        };
        const WS_EX_TOPMOST: i32 = 0x0000_0008;
        if hwnd == 0 {
            return Err("没有前台窗口".into());
        }
        unsafe {
            let style = GetWindowLongW(hwnd as HWND, GWL_EXSTYLE);
            let topmost = style & WS_EX_TOPMOST != 0;
            SetWindowPos(
                hwnd as HWND,
                if topmost { HWND_NOTOPMOST } else { HWND_TOPMOST },
                0,
                0,
                0,
                0,
                SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
            );
        }
        Ok(())
    }

    /// 这个窗口所在显示器的工作区（不含任务栏）：`(x, y, 宽, 高)`，物理像素。
    /// 窗口的**真实**矩形（去掉 Win10 那圈隐形阴影边框）。
    ///
    /// `GetWindowRect` 在 Win10 上会把 DWM 的阴影算进去，四周各多出 7~8px ——
    /// 照着它摆窗口会越挪越小、对齐也差一点点。优先问 DWM 要「可见边框」。
    pub fn window_rect_exact(hwnd: isize) -> Option<(i32, i32, i32, i32)> {
        use windows_sys::Win32::Graphics::Dwm::DwmGetWindowAttribute;
        use windows_sys::Win32::UI::WindowsAndMessaging::GetWindowRect;
        if hwnd == 0 {
            return None;
        }
        const DWMWA_EXTENDED_FRAME_BOUNDS: u32 = 9;
        unsafe {
            let mut rect = RECT { left: 0, top: 0, right: 0, bottom: 0 };
            let ok = DwmGetWindowAttribute(
                hwnd as HWND,
                DWMWA_EXTENDED_FRAME_BOUNDS,
                &mut rect as *mut RECT as *mut _,
                std::mem::size_of::<RECT>() as u32,
            ) == 0;
            if !ok || rect.right <= rect.left || rect.bottom <= rect.top {
                if GetWindowRect(hwnd as HWND, &mut rect) == 0 {
                    return None;
                }
            }
            Some((rect.left, rect.top, rect.right - rect.left, rect.bottom - rect.top))
        }
    }

    /// 移动 / 调整大小（`w`/`h` 传 0 表示不动那一维）。
    pub fn move_resize_window(hwnd: isize, x: i32, y: i32, width: i32, height: i32) {
        use windows_sys::Win32::UI::WindowsAndMessaging::{
            SetWindowPos, SWP_NOACTIVATE, SWP_NOZORDER,
        };
        if hwnd == 0 {
            return;
        }
        unsafe {
            SetWindowPos(
                hwnd as HWND,
                std::ptr::null_mut(),
                x,
                y,
                width.max(0),
                height.max(0),
                SWP_NOZORDER | SWP_NOACTIVATE,
            );
        }
    }

    /// 收集所有显示器的工作区（含任务栏以外区域），按系统枚举顺序。
fn monitor_areas() -> Vec<(i32, i32, i32, i32)> {
        use windows_sys::Win32::Foundation::{LPARAM, RECT, TRUE};
        use windows_sys::Win32::Graphics::Gdi::{EnumDisplayMonitors, GetMonitorInfoW, MONITORINFO};
        unsafe extern "system" fn each(
            monitor: *mut std::ffi::c_void,
            _dc: *mut std::ffi::c_void,
            _rect: *mut RECT,
            data: LPARAM,
        ) -> windows_sys::Win32::Foundation::BOOL {
            let list = &mut *(data as *mut Vec<(i32, i32, i32, i32)>);
            let mut info: MONITORINFO = std::mem::zeroed();
            info.cbSize = std::mem::size_of::<MONITORINFO>() as u32;
            if GetMonitorInfoW(monitor, &mut info) != 0 {
                let work = info.rcWork;
                list.push((
                    work.left,
                    work.top,
                    work.right - work.left,
                    work.bottom - work.top,
                ));
            }
            TRUE
        }
        let mut list: Vec<(i32, i32, i32, i32)> = Vec::new();
        unsafe {
            EnumDisplayMonitors(
                std::ptr::null_mut(),
                std::ptr::null(),
                Some(each),
                &mut list as *mut Vec<(i32, i32, i32, i32)> as LPARAM,
            );
        }
        list
    }

    /// 所有**当前活跃**显示器的整屏矩形（`(x, y, w, h)`，物理像素，含任务栏）。
    ///
    /// 和 [`monitor_work_rects`] 的区别只是这个含任务栏。悬浮按钮「还在不在看得见
    /// 的屏幕上」用它判：按钮允许压在任务栏那一小条上，用工作区判会被误当成掉线。
    pub fn monitor_rects() -> Vec<(i32, i32, i32, i32)> {
        use windows_sys::Win32::Foundation::{LPARAM, RECT, TRUE};
        use windows_sys::Win32::Graphics::Gdi::{EnumDisplayMonitors, GetMonitorInfoW, MONITORINFO};
        unsafe extern "system" fn each(
            monitor: *mut std::ffi::c_void,
            _dc: *mut std::ffi::c_void,
            _rect: *mut RECT,
            data: LPARAM,
        ) -> windows_sys::Win32::Foundation::BOOL {
            let list = &mut *(data as *mut Vec<(i32, i32, i32, i32)>);
            let mut info: MONITORINFO = std::mem::zeroed();
            info.cbSize = std::mem::size_of::<MONITORINFO>() as u32;
            if GetMonitorInfoW(monitor, &mut info) != 0 {
                let r = info.rcMonitor;
                list.push((r.left, r.top, r.right - r.left, r.bottom - r.top));
            }
            TRUE
        }
        let mut list: Vec<(i32, i32, i32, i32)> = Vec::new();
        unsafe {
            EnumDisplayMonitors(
                std::ptr::null_mut(),
                std::ptr::null(),
                Some(each),
                &mut list as *mut Vec<(i32, i32, i32, i32)> as LPARAM,
            );
        }
        list
    }

    /// 显示器数量。
    pub fn monitor_count() -> usize {
        monitor_areas().len().max(1)
    }

    /// 第 `index`（从 1 开始）块屏的工作区：`(x, y, w, h)`。
    /// 读文件的**真实版本号**（PE 的 VS_FIXEDFILEINFO，和 AHK 的 `FileGetVersion` 同源）。
    ///
    /// 返回 `(major << 48) | (minor << 32) | (build << 16) | (revision)`，
    /// 直接按 u64 比大小就是「谁的版本新」。
    pub fn file_version(path: &str) -> Option<u64> {
        use windows_sys::Win32::Storage::FileSystem::{
            GetFileVersionInfoSizeW, GetFileVersionInfoW, VerQueryValueW,
        };

        #[repr(C)]
        #[derive(Default)]
        struct FixedFileInfo {
            signature: u32,
            struct_version: u32,
            file_version_ms: u32,
            file_version_ls: u32,
            product_version_ms: u32,
            product_version_ls: u32,
            file_flags_mask: u32,
            file_flags: u32,
            file_os: u32,
            file_type: u32,
            file_subtype: u32,
            file_date_ms: u32,
            file_date_ls: u32,
        }

        let wide: Vec<u16> = path.encode_utf16().chain(std::iter::once(0)).collect();
        unsafe {
            let size = GetFileVersionInfoSizeW(wide.as_ptr(), std::ptr::null_mut());
            if size == 0 {
                return None;
            }
            let mut buffer = vec![0u8; size as usize];
            if GetFileVersionInfoW(
                wide.as_ptr(),
                0,
                size,
                buffer.as_mut_ptr() as *mut _,
            ) == 0
            {
                return None;
            }
            let mut block: *mut std::ffi::c_void = std::ptr::null_mut();
            let mut len: u32 = 0;
            let sub: Vec<u16> = "\\\u{0}".encode_utf16().collect();
            if VerQueryValueW(
                buffer.as_ptr() as *const _,
                sub.as_ptr(),
                &mut block,
                &mut len,
            ) == 0
                || block.is_null()
                || (len as usize) < std::mem::size_of::<FixedFileInfo>()
            {
                return None;
            }
            let info = &*(block as *const FixedFileInfo);
            // 0xFEEF04BD 是固定签名，对不上说明拿到的不是这段结构
            if info.signature != 0xFEEF_04BD {
                return None;
            }
            Some(
                ((info.file_version_ms as u64) << 32)
                    | ((info.file_version_ls as u64) & 0xFFFF_FFFF),
            )
        }
    }

    /// 把输入法的「组字窗 + 候选窗」钉到窗口里的某个点（物理像素的窗口坐标）。
    ///
    /// gpui 在 `WM_IME_STARTCOMPOSITION` 时会自己算一次位置，但它是按
    /// `bounds_for_range` 推的；我们的搜索框外面还套了容器，某些时候算出来的位置
    /// 会飘到窗口外面。这里在每次输入变化后再钉一次，作为兜底。
    pub fn set_ime_position(hwnd: isize, x: i32, y: i32) {
        use windows_sys::Win32::UI::Input::Ime::{
            ImmGetContext, ImmReleaseContext, ImmSetCandidateWindow, ImmSetCompositionWindow,
            CANDIDATEFORM, COMPOSITIONFORM, CFS_CANDIDATEPOS, CFS_POINT,
        };
        if hwnd == 0 {
            return;
        }
        unsafe {
            let ctx = ImmGetContext(hwnd as _);
            if ctx.is_null() {
                return;
            }
            let composition = COMPOSITIONFORM {
                dwStyle: CFS_POINT,
                ptCurrentPos: POINT { x, y },
                rcArea: std::mem::zeroed(),
            };
            let _ = ImmSetCompositionWindow(ctx, &composition);
            let candidate = CANDIDATEFORM {
                dwIndex: 0,
                dwStyle: CFS_CANDIDATEPOS,
                ptCurrentPos: POINT { x, y },
                rcArea: std::mem::zeroed(),
            };
            let _ = ImmSetCandidateWindow(ctx, &candidate);
            let _ = ImmReleaseContext(hwnd as _, ctx);
        }
    }

    /// 去掉窗口的「可调整大小」边框。
    ///
    /// 无边框窗口默认还带着 `WS_THICKFRAME`：鼠标贴到边上就会出现双箭头光标，
    /// 还能拖着改尺寸（搜索框是固定尺寸，这个手感是多余的）。
    pub fn disable_resize(hwnd: isize) {
        use windows_sys::Win32::UI::WindowsAndMessaging::{
            GetWindowLongPtrW, SetWindowLongPtrW, GWL_STYLE, WS_THICKFRAME,
        };
        if hwnd == 0 {
            return;
        }
        unsafe {
            let style = GetWindowLongPtrW(hwnd as _, GWL_STYLE);
            SetWindowLongPtrW(
                hwnd as _,
                GWL_STYLE,
                style & !(WS_THICKFRAME as isize),
            );
        }
    }

    /// 光标所在那块监视器的**完整**范围（含任务栏，物理像素）。
    ///
    /// gpui 的 `display.bounds()` 给的是「工作区」（扣掉任务栏），菜单贴着任务栏
    /// 呼出时会被它挤上去，看着离鼠标有一段距离。用户明确要「就在鼠标那儿，
    /// 盖住任务栏也行」，所以这里拿整块屏。
    /// 光标所在显示器的缩放比例（跨屏不同 DPI 时必须按**那一块**算）。
    ///
    /// 以前「拿任意一个已有窗口」的 `scale_factor()`：主窗口在主屏上就是 1.0，
    /// 光标挪到 2.0 的副屏后菜单仍按 1.0 摆 —— 窗口物理尺寸翻倍、内容只画左上角
    /// 四分之一，其余是白底（用户截图里那块大白板）。
    pub fn scale_factor_at_cursor() -> Option<f32> {
        use windows_sys::Win32::Foundation::POINT;
        use windows_sys::Win32::Graphics::Gdi::{MonitorFromPoint, MONITOR_DEFAULTTONEAREST};
        use windows_sys::Win32::UI::HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI};
        let mut point = POINT { x: 0, y: 0 };
        unsafe {
            windows_sys::Win32::UI::WindowsAndMessaging::GetCursorPos(&mut point);
            let monitor = MonitorFromPoint(point, MONITOR_DEFAULTTONEAREST);
            if monitor.is_null() {
                return None;
            }
            let (mut dpi_x, mut dpi_y) = (96u32, 96u32);
            if GetDpiForMonitor(monitor, MDT_EFFECTIVE_DPI, &mut dpi_x, &mut dpi_y) != 0 {
                return None;
            }
            Some(dpi_x as f32 / 96.0)
        }
    }

    /// 某个**物理像素点**所在那块屏的 DPI 比例（`GetDpiForMonitor`）。
    pub fn scale_factor_at_point(x: i32, y: i32) -> Option<f32> {
        use windows_sys::Win32::Foundation::POINT;
        use windows_sys::Win32::Graphics::Gdi::{MonitorFromPoint, MONITOR_DEFAULTTONEAREST};
        use windows_sys::Win32::UI::HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI};
        let point = POINT { x, y };
        unsafe {
            let monitor = MonitorFromPoint(point, MONITOR_DEFAULTTONEAREST);
            if monitor.is_null() {
                return None;
            }
            let (mut dpi_x, mut dpi_y) = (96u32, 96u32);
            if GetDpiForMonitor(monitor, MDT_EFFECTIVE_DPI, &mut dpi_x, &mut dpi_y) != 0 {
                return None;
            }
            Some(dpi_x as f32 / 96.0)
        }
    }

    pub fn monitor_rect_at_cursor() -> Option<(i32, i32, i32, i32)> {
        use windows_sys::Win32::Foundation::POINT;
        use windows_sys::Win32::Graphics::Gdi::{
            GetMonitorInfoW, MonitorFromPoint, MONITORINFO, MONITOR_DEFAULTTONEAREST,
        };
        let mut point = POINT { x: 0, y: 0 };
        unsafe {
            windows_sys::Win32::UI::WindowsAndMessaging::GetCursorPos(&mut point);
            let monitor = MonitorFromPoint(point, MONITOR_DEFAULTTONEAREST);
            if monitor.is_null() {
                return None;
            }
            let mut info: MONITORINFO = std::mem::zeroed();
            info.cbSize = std::mem::size_of::<MONITORINFO>() as u32;
            if GetMonitorInfoW(monitor, &mut info) == 0 {
                return None;
            }
            let r = info.rcMonitor;
            Some((r.left, r.top, r.right - r.left, r.bottom - r.top))
        }
    }

    /// 光标所在显示器的工作区（物理像素：left, top, width, height，已扣任务栏）。
    pub fn monitor_work_rect_at_cursor() -> Option<(i32, i32, i32, i32)> {
        use windows_sys::Win32::Foundation::POINT;
        use windows_sys::Win32::Graphics::Gdi::{
            GetMonitorInfoW, MonitorFromPoint, MONITORINFO, MONITOR_DEFAULTTONEAREST,
        };
        let mut point = POINT { x: 0, y: 0 };
        unsafe {
            windows_sys::Win32::UI::WindowsAndMessaging::GetCursorPos(&mut point);
            let monitor = MonitorFromPoint(point, MONITOR_DEFAULTTONEAREST);
            if monitor.is_null() {
                return None;
            }
            let mut info: MONITORINFO = std::mem::zeroed();
            info.cbSize = std::mem::size_of::<MONITORINFO>() as u32;
            if GetMonitorInfoW(monitor, &mut info) == 0 {
                return None;
            }
            let r = info.rcWork;
            Some((r.left, r.top, r.right - r.left, r.bottom - r.top))
        }
    }

    pub fn monitor_work_area(index: usize) -> Option<(i32, i32, i32, i32)> {
        monitor_areas().get(index.saturating_sub(1)).copied()
    }

    /// 所有**当前活跃**显示器的工作区：`(x, y, w, h)`（物理像素，已扣任务栏）。
    ///
    /// 副屏被关闭 / 断开后，它就不在这个列表里了 —— 悬浮按钮用它判断
    /// 「自己还在不在某个看得见的屏幕范围内」。
    pub fn monitor_work_rects() -> Vec<(i32, i32, i32, i32)> {
        monitor_areas()
    }

    /// 结束某个进程。`force` = 强杀（不给它保存的机会）。
    /// 所有正在运行的 AHK v1 脚本（按隐藏主窗口的标题取脚本名）。
    ///
    /// AHK v1 每个脚本都有一个 class 为 `AutoHotkey` 的隐藏主窗口，标题就是脚本
    /// 全路径（或脚本名）—— 原版的插件管理器就是靠这个「看谁在跑」的。
    /// 这样别人手动双击启动的插件也能被认出来（没 pid 文件也不影响）。
    /// `(hwnd, 标题)`：所有 class 为 `AutoHotkey` 的窗口（含隐藏的主窗口）。
    pub fn ahk_windows() -> Vec<(isize, String)> {
        use windows_sys::Win32::UI::WindowsAndMessaging::{
            EnumWindows, GetClassNameW, GetWindowTextW,
        };
        unsafe extern "system" fn walk(hwnd: *mut core::ffi::c_void, data: isize) -> i32 {
            let out = &mut *(data as *mut Vec<(isize, String)>);
            let mut class = [0u16; 64];
            let len = GetClassNameW(hwnd, class.as_mut_ptr(), class.len() as i32);
            if len <= 0 {
                return 1;
            }
            if !String::from_utf16_lossy(&class[..len as usize])
                .eq_ignore_ascii_case("AutoHotkey")
            {
                return 1;
            }
            let mut title = [0u16; 512];
            let len = GetWindowTextW(hwnd, title.as_mut_ptr(), title.len() as i32);
            out.push((
                hwnd as isize,
                String::from_utf16_lossy(&title[..len.max(0) as usize]),
            ));
            1
        }
        let mut out: Vec<(isize, String)> = Vec::new();
        unsafe {
            EnumWindows(Some(walk), &mut out as *mut _ as isize);
        }
        out
    }

    pub fn ahk_window_scripts() -> Vec<String> {
        use windows_sys::Win32::UI::WindowsAndMessaging::{
            EnumWindows, GetClassNameW, GetWindowTextW,
        };
        unsafe extern "system" fn walk(hwnd: *mut core::ffi::c_void, data: isize) -> i32 {
            let out = &mut *(data as *mut Vec<String>);
            let mut class = [0u16; 64];
            let len = GetClassNameW(hwnd, class.as_mut_ptr(), class.len() as i32);
            if len <= 0 {
                return 1;
            }
            let class = String::from_utf16_lossy(&class[..len as usize]);
            if !class.eq_ignore_ascii_case("AutoHotkey") {
                return 1;
            }
            let mut title = [0u16; 512];
            let len = GetWindowTextW(hwnd, title.as_mut_ptr(), title.len() as i32);
            if len > 0 {
                out.push(String::from_utf16_lossy(&title[..len as usize]));
            }
            1
        }
        let mut titles: Vec<String> = Vec::new();
        unsafe {
            EnumWindows(Some(walk), &mut titles as *mut _ as isize);
        }
        titles
    }

    /// 找属于这个 pid 的**顶层窗口**（隐藏的也算）—— 给 AHK 脚本发托盘菜单命令用。
    pub fn window_of_pid(pid: u32) -> Option<isize> {
        use windows_sys::Win32::UI::WindowsAndMessaging::{EnumWindows, GetWindowThreadProcessId};
        unsafe extern "system" fn walk(hwnd: *mut core::ffi::c_void, data: isize) -> i32 {
            let (target, out) = &mut *(data as *mut (u32, Option<isize>));
            let mut owner = 0u32;
            GetWindowThreadProcessId(hwnd, &mut owner);
            if owner == *target && out.is_none() {
                *out = Some(hwnd as isize);
                return 0; // 找到一个就够
            }
            1
        }
        let mut pair: (u32, Option<isize>) = (pid, None);
        unsafe {
            EnumWindows(Some(walk), &mut pair as *mut _ as isize);
        }
        pair.1
    }

    /// 往窗口发一条 `WM_COMMAND`（AHK 的托盘菜单命令就是这么发的）。
    pub fn post_wm_command(hwnd: isize, id: usize) {
        use windows_sys::Win32::UI::WindowsAndMessaging::{PostMessageW, WM_COMMAND};
        unsafe {
            PostMessageW(hwnd as *mut core::ffi::c_void, WM_COMMAND, id, 0);
        }
    }

    /// 把输入法的候选窗抬到置顶层最上面。
    ///
    /// 中文输入法的候选窗是 IME 自己创建的置顶窗口，和我们置顶的菜单**同级**；
    /// 同级里谁晚出现谁在上面，所以菜单一刷新，候选就被压住了（用户实测）。
    /// 这里定期扫一遍，凡是类名像 IME 候选窗的都 `HWND_TOPMOST` + 抬到最前。
    pub fn raise_ime_windows() {
        use windows_sys::Win32::UI::WindowsAndMessaging::{
            EnumWindows, GetClassNameW, IsWindowVisible, SetWindowPos, HWND_TOPMOST, SWP_NOACTIVATE,
            SWP_NOMOVE, SWP_NOSIZE,
        };
        unsafe extern "system" fn walk(hwnd: *mut core::ffi::c_void, data: isize) -> i32 {
            let raised = &mut *(data as *mut usize);
            if IsWindowVisible(hwnd) == 0 {
                return 1;
            }
            let mut class = [0u16; 128];
            let len = GetClassNameW(hwnd, class.as_mut_ptr(), class.len() as i32);
            if len <= 0 {
                return 1;
            }
            let class = String::from_utf16_lossy(&class[..len as usize]).to_ascii_uppercase();
            // Microsoft 拼音 / 五笔 / 日文 IME 的候选窗类名都在这个范围里
            let is_ime = class.contains("IME")
                || class.contains("CANDIDATE")
                || class.contains("MSCTF")
                || class.contains("SOFTKBD");
            if !is_ime {
                return 1;
            }
            SetWindowPos(
                hwnd,
                HWND_TOPMOST,
                0,
                0,
                0,
                0,
                SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
            );
            *raised += 1;
            1
        }
        let mut raised: usize = 0;
        unsafe {
            EnumWindows(Some(walk), &mut raised as *mut _ as isize);
        }
    }

    static MOUSE_BITS: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(0);
    /// 「这颗键属于某条带第二键的组合」——按下时标上，抬起时清掉
    static MOUSE_ARMED: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(0);
    /// 「这次按下已经被组合用掉了」——抬起时要吞掉，别让目标程序收到右键
    /// （否则 `RButton+A` 触发之后，松开右键会弹它自己的右键菜单）
    static MOUSE_USED: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(0);
    /// 「这颗键还单独绑着别的动作」：按下被组合预吞后，抬起时**不要**补发点击，
    /// 交给 hotkey 那边延时执行那条单键绑定（`XButton2` 弹菜单 + `XButton2+X` 两件事）
    static MOUSE_ARMED_PLAIN: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(0);

    /// 补发一次鼠标点击（我们自己注入的，钩子会放行）。
    ///
    /// 用在「按下被组合吞掉了、但组合没触发」的情况：用户在别的程序里
    /// 单按右键，本来该弹它的菜单，我们吞了 down 就得把这次点击补回去。
    pub fn replay_mouse_click(bit: u8) {
        // **不能在钩子回调里同步发**：钩子要立刻返回，不然这次注入会排在
        // 我们自己后面等，右键菜单看起来「慢了好几拍」（用户实测）。
        // 丢给一个小线程，1ms 后再注入。
        std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(1));
            replay_mouse_click_now(bit);
        });
    }

    fn replay_mouse_click_now(bit: u8) {
        use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
            SendInput, INPUT, INPUT_0, INPUT_MOUSE, MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP,
            MOUSEEVENTF_MIDDLEDOWN, MOUSEEVENTF_MIDDLEUP, MOUSEEVENTF_RIGHTDOWN,
            MOUSEEVENTF_RIGHTUP, MOUSEEVENTF_XDOWN, MOUSEEVENTF_XUP, MOUSEINPUT,
        };
        let (down, up, data) = match bit {
            1 => (MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP, 0u32),
            2 => (MOUSEEVENTF_RIGHTDOWN, MOUSEEVENTF_RIGHTUP, 0),
            4 => (MOUSEEVENTF_MIDDLEDOWN, MOUSEEVENTF_MIDDLEUP, 0),
            8 => (MOUSEEVENTF_XDOWN, MOUSEEVENTF_XUP, 1),
            _ => (MOUSEEVENTF_XDOWN, MOUSEEVENTF_XUP, 2),
        };
        let mut events: Vec<INPUT> = Vec::new();
        for flags in [down, up] {
            events.push(INPUT {
                r#type: INPUT_MOUSE,
                Anonymous: INPUT_0 {
                    mi: MOUSEINPUT {
                        dx: 0,
                        dy: 0,
                        mouseData: data,
                        dwFlags: flags,
                        time: 0,
                        dwExtraInfo: INJECT_MAGIC,
                    },
                },
            });
        }
        unsafe {
            SendInput(
                events.len() as u32,
                events.as_ptr(),
                std::mem::size_of::<INPUT>() as i32,
            );
        }
    }

    /// 标「这颗鼠标键可能要用在 RButton+X 这类组合里」。
    pub fn arm_mouse_combo(bit: u8) {
        if bit != 0 {
            MOUSE_ARMED.fetch_or(bit, std::sync::atomic::Ordering::Relaxed);
        }
    }

    /// 这颗键还单独绑着动作：抬起时不要补发点击。
    pub fn mark_mouse_plain(bit: u8) {
        if bit != 0 {
            MOUSE_ARMED_PLAIN.fetch_or(bit, std::sync::atomic::Ordering::Relaxed);
        }
    }

    /// 组合用掉了没有。
    pub fn mouse_combo_used(bit: u8) -> bool {
        MOUSE_USED.load(std::sync::atomic::Ordering::Relaxed) & bit != 0
    }

    /// 组合真的触发了：抬起时把这颗键的 up 吞掉。
    pub fn consume_mouse_combo(bit: u8) {
        if bit != 0 {
            MOUSE_USED.fetch_or(bit, std::sync::atomic::Ordering::Relaxed);
        }
    }

    /// 鼠标五个键此刻是不是按着：`[左, 右, 中, 侧1, 侧2]`。
    ///
    /// 双键组合 `RButton+A` 要判断「右键还按着吗」——以前只查键盘的 HELD 集合，
    /// 鼠标键永远算「没按住」，所以这类写法怎么按都不触发。
    /// 「物理上还按着哪几颗鼠标键」——**只问系统**，不看钩子自己记的位图。
    ///
    /// 钩子里被吞掉的那一下（比如 `RButton+X` 组合预吞了右键 down）不会写进
    /// `MOUSE_BITS`，于是 `mouse_buttons_down()` 会报「右键没按」。
    /// `Up` 组合判定「第一颗还按着没」必须用这个。
    pub fn async_mouse_buttons() -> [bool; 5] {
        use windows_sys::Win32::UI::Input::KeyboardAndMouse::GetAsyncKeyState;
        const VKS: [i32; 5] = [0x01, 0x02, 0x04, 0x05, 0x06];
        let mut out = [false; 5];
        for (index, vk) in VKS.iter().enumerate() {
            out[index] = unsafe { GetAsyncKeyState(*vk) } as u16 & 0x8000 != 0;
        }
        out
    }

    /// 现在有没有任何鼠标键按着（组合键触发时用来避开「抓选中内容」那段等待）。
    pub fn any_mouse_button_down() -> bool {
        mouse_buttons_down().iter().any(|down| *down)
    }

    /// Android 风格…… 不，只是「让系统自己开」：ShellExecute 打开程序 / 文档 / 网址。
    ///
    /// 这就是 AHK v1 的 `Run` 在做的事（`ShellExecuteExW`）：路径带不带引号、
    /// 是不是 exe 都不重要，系统按关联去处理。
    pub fn shell_execute(program: &str, args: &str) -> Result<(), String> {
        use windows_sys::Win32::UI::Shell::ShellExecuteW;
        use windows_sys::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
        fn wide(text: &str) -> Vec<u16> {
            text.encode_utf16().chain(std::iter::once(0)).collect()
        }
        let verb = wide("open");
        let file = wide(program);
        let params = wide(args);
        let result = unsafe {
            ShellExecuteW(
                std::ptr::null_mut(),
                verb.as_ptr(),
                file.as_ptr(),
                params.as_ptr(),
                std::ptr::null(),
                SW_SHOWNORMAL,
            )
        } as isize;
        // ShellExecuteW 返回值 <= 32 就是失败（32 = 成功起了一个进程）
        if result <= 32 {
            return Err(format!("系统拒绝打开（ShellExecute 返回 {result}）"));
        }
        Ok(())
    }

    /// 后台（不弹窗）启动一个程序：`SW_HIDE` + 不给它前台。
    ///
    /// Everything 用普通 `Command::spawn` 起来会把主窗口摆到桌面上（用户报
    /// 「随本程序启动时会弹出 Everything 窗口」，原版 RunAny 是后台起来的）。
    pub fn spawn_hidden(command: &str) -> Result<(), String> {
        use windows_sys::Win32::System::Threading::{
            CreateProcessW, CREATE_NEW_CONSOLE, STARTF_USESHOWWINDOW, STARTUPINFOW,
        };
        const SW_HIDE: u16 = 0;
        let mut line: Vec<u16> = command.encode_utf16().collect();
        line.push(0);
        let mut startup: STARTUPINFOW = unsafe { std::mem::zeroed() };
        startup.cb = std::mem::size_of::<STARTUPINFOW>() as u32;
        startup.dwFlags = STARTF_USESHOWWINDOW;
        startup.wShowWindow = SW_HIDE;
        let mut info: windows_sys::Win32::System::Threading::PROCESS_INFORMATION =
            unsafe { std::mem::zeroed() };
        let ok = unsafe {
            CreateProcessW(
                std::ptr::null(),
                line.as_mut_ptr(),
                std::ptr::null(),
                std::ptr::null(),
                0,
                CREATE_NEW_CONSOLE,
                std::ptr::null(),
                std::ptr::null(),
                &startup,
                &mut info,
            )
        };
        if ok == 0 {
            let code = unsafe { windows_sys::Win32::Foundation::GetLastError() };
            return Err(format!("后台启动失败（错误码 {code}）"));
        }
        unsafe {
            windows_sys::Win32::Foundation::CloseHandle(info.hThread);
            windows_sys::Win32::Foundation::CloseHandle(info.hProcess);
        }
        Ok(())
    }

    /// 用 CreateProcess 跑一整条命令行（AHK 的 `Run` 就是这么干的）。
    ///
    /// 为什么要这个而不是 ShellExecute：`cmd.exe /K ping 1.2.3.4 -t` 交给
    /// ShellExecute 时，它会把 cmd.exe 当成「文档」去找关联，最后拉起来的
    /// 是 WinSxS 里那份 32 位 cmd，参数全乱（用户实测：报「错误的参数」）。
    /// CreateProcess 直接把**整条命令行**交给系统解析，和 AHK 一致。
    pub fn create_process(command: &str) -> Result<(), String> {
        use windows_sys::Win32::System::Threading::{
            CreateProcessW, CREATE_NEW_CONSOLE, STARTUPINFOW,
        };
        let mut line: Vec<u16> = command.encode_utf16().collect();
        line.push(0);
        let mut startup: STARTUPINFOW = unsafe { std::mem::zeroed() };
        startup.cb = std::mem::size_of::<STARTUPINFOW>() as u32;
        let mut info: windows_sys::Win32::System::Threading::PROCESS_INFORMATION =
            unsafe { std::mem::zeroed() };
        let ok = unsafe {
            CreateProcessW(
                std::ptr::null(),
                line.as_mut_ptr(),
                std::ptr::null(),
                std::ptr::null(),
                0,
                CREATE_NEW_CONSOLE,
                std::ptr::null(),
                std::ptr::null(),
                &startup,
                &mut info,
            )
        };
        if ok == 0 {
            let code = unsafe { windows_sys::Win32::Foundation::GetLastError() };
            return Err(format!("CreateProcess 失败（错误码 {code}）"));
        }
        unsafe {
            windows_sys::Win32::Foundation::CloseHandle(info.hThread);
            windows_sys::Win32::Foundation::CloseHandle(info.hProcess);
        }
        Ok(())
    }

    /// 在 PATH 里找一个程序（`cmd.exe` / `notepad.exe` 这种裸名字）。
    ///
    /// ShellExecute 对裸名字的解析在部分机器上不灵（用户实测 `cmd.exe /K ping …`
    /// 直接报「错误的参数」）。先自己解析成完整路径，再交给系统就稳了。
    pub fn resolve_on_path(program: &str) -> Option<String> {
        use windows_sys::Win32::Storage::FileSystem::SearchPathW;
        fn wide(text: &str) -> Vec<u16> {
            text.encode_utf16().chain(std::iter::once(0)).collect()
        }
        let name = wide(program);
        let mut buffer = vec![0u16; 1024];
        let found = unsafe {
            SearchPathW(
                std::ptr::null(),
                name.as_ptr(),
                std::ptr::null(),
                buffer.len() as u32,
                buffer.as_mut_ptr(),
                std::ptr::null_mut(),
            )
        };
        if found == 0 || found as usize >= buffer.len() {
            return None;
        }
        Some(String::from_utf16_lossy(&buffer[..found as usize]))
    }

    /// 把「注册表编辑器上次停在哪儿」写进 HKCU（原版 RunAny 的
    /// `system_regedit_zz` 就是干这个：写 `Regedit\LastKey` 再拉起 regedit）。
    ///
    /// 用 RegSetValueEx 而不是 `reg.exe`：后者在有些机器上会被安全软件拦掉，
    /// 而且多起一个进程没必要。
    pub fn reg_write_last_key(last_key: &str) -> Result<(), String> {
        use windows_sys::Win32::System::Registry::{
            RegCloseKey, RegCreateKeyExW, RegSetValueExW, HKEY_CURRENT_USER, KEY_WRITE,
            REG_OPTION_NON_VOLATILE, REG_SZ,
        };
        fn wide(text: &str) -> Vec<u16> {
            let mut out: Vec<u16> = text.encode_utf16().collect();
            out.push(0);
            out
        }
        let subkey = wide(
            r"Software\Microsoft\Windows\CurrentVersion\Applets\Regedit",
        );
        let name = wide("LastKey");
        let mut key: *mut core::ffi::c_void = std::ptr::null_mut();
        let mut disposition: u32 = 0;
        let opened = unsafe {
            RegCreateKeyExW(
                HKEY_CURRENT_USER,
                subkey.as_ptr(),
                0,
                std::ptr::null(),
                REG_OPTION_NON_VOLATILE,
                KEY_WRITE,
                std::ptr::null(),
                &mut key,
                &mut disposition,
            )
        };
        if opened != 0 {
            return Err(format!("打不开注册表键（错误码 {opened}）"));
        }
        // REG_SZ 要有结尾的 0，字节数包含它
        let data = wide(last_key);
        let bytes = (data.len() * 2) as u32;
        let written = unsafe {
            RegSetValueExW(
                key,
                name.as_ptr(),
                0,
                REG_SZ,
                data.as_ptr() as *const u8,
                bytes,
            )
        };
        unsafe {
            RegCloseKey(key);
        }
        if written != 0 {
            return Err(format!("写注册表失败（错误码 {written}）"));
        }
        Ok(())
    }

    pub fn mouse_buttons_down() -> [bool; 5] {
        // 优先用钩子自己记的位图（物理按下立刻就能读到）；
        // 钩子还没收到过事件（比如刚启动）时再退回系统查询。
        let bits = MOUSE_BITS.load(std::sync::atomic::Ordering::Relaxed);
        if bits != 0 {
            return [
                bits & 1 != 0,
                bits & 2 != 0,
                bits & 4 != 0,
                bits & 8 != 0,
                bits & 16 != 0,
            ];
        }
        use windows_sys::Win32::UI::Input::KeyboardAndMouse::GetAsyncKeyState;
        const VK_LBUTTON: i32 = 0x01;
        const VK_RBUTTON: i32 = 0x02;
        const VK_MBUTTON: i32 = 0x04;
        const VK_XBUTTON1: i32 = 0x05;
        const VK_XBUTTON2: i32 = 0x06;
        let down = |vk: i32| unsafe { GetAsyncKeyState(vk) as u16 & 0x8000 != 0 };
        [
            down(VK_LBUTTON),
            down(VK_RBUTTON),
            down(VK_MBUTTON),
            down(VK_XBUTTON1),
            down(VK_XBUTTON2),
        ]
    }

    /// 这个 pid 还活着吗（插件管理里判断「我们启动的那份还在不在」）。
    pub fn process_alive(pid: u32) -> bool {
        use windows_sys::Win32::Foundation::{CloseHandle, STILL_ACTIVE};
        use windows_sys::Win32::System::Threading::{
            GetExitCodeProcess, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION,
        };
        unsafe {
            let handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
            if handle.is_null() {
                return false;
            }
            let mut code = 0u32;
            let ok = GetExitCodeProcess(handle, &mut code) != 0;
            let _ = CloseHandle(handle);
            ok && code == STILL_ACTIVE as u32
        }
    }

    pub fn kill_process(pid: u32, force: bool) -> bool {
        use windows_sys::Win32::System::Threading::{
            OpenProcess, TerminateProcess, PROCESS_TERMINATE,
        };
        if pid == 0 {
            return false;
        }
        unsafe {
            let handle = OpenProcess(PROCESS_TERMINATE, 0, pid);
            if handle.is_null() {
                return false;
            }
            let code = TerminateProcess(handle, if force { 1 } else { 0 });
            let _ = windows_sys::Win32::Foundation::CloseHandle(handle);
            code != 0
        }
    }

    /// 按「同一条路径的程序」收集所有相关进程（结束所有同名窗服用）。
    pub fn sibling_processes(path: &str) -> Vec<u32> {
        use windows_sys::Win32::System::Threading::{
            OpenProcess, QueryFullProcessImageNameW, PROCESS_QUERY_LIMITED_INFORMATION,
        };
        use windows_sys::Win32::UI::WindowsAndMessaging::{
            EnumWindows, GetWindowThreadProcessId,
        };
        let mut pids: Vec<u32> = Vec::new();
        unsafe extern "system" fn each(hwnd: HWND, data: LPARAM) -> windows_sys::Win32::Foundation::BOOL {
            let (path, pids) = &mut *(data as *mut (String, Vec<u32>));
            let mut pid = 0u32;
            GetWindowThreadProcessId(hwnd, &mut pid);
            if pid == 0 || pids.contains(&pid) {
                return 1;
            }
            let handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
            if handle.is_null() {
                return 1;
            }
            let mut buffer = vec![0u16; 1024];
            let mut size = buffer.len() as u32;
            if QueryFullProcessImageNameW(handle, 0, buffer.as_mut_ptr(), &mut size) != 0 {
                let text = String::from_utf16_lossy(&buffer[..size as usize]);
                if text.eq_ignore_ascii_case(path) {
                    pids.push(pid);
                }
            }
            let _ = windows_sys::Win32::Foundation::CloseHandle(handle);
            1
        }
        let mut data = (path.to_string(), pids);
        unsafe {
            EnumWindows(Some(each), &mut data as *mut (String, Vec<u32>) as LPARAM);
        }
        pids = data.1;
        pids
    }

    /// 给窗口加/去 `WS_EX_NOACTIVATE`：加了之后 `ShowWindow` 不会抢前台。
    ///
    /// 「呼出菜单不抢焦点」就靠它 —— 用户正在重命名文件时弹菜单，
    /// 没有它重命名框会失焦（等于在别处点了一下）。
    pub fn set_no_activate(hwnd: isize, no_activate: bool) {
        use windows_sys::Win32::UI::WindowsAndMessaging::{
            GetWindowLongPtrW, SetWindowLongPtrW, GWL_EXSTYLE,
        };
        const WS_EX_NOACTIVATE: isize = 0x0800_0000;
        if hwnd == 0 {
            return;
        }
        unsafe {
            let style = GetWindowLongPtrW(hwnd as HWND, GWL_EXSTYLE);
            let next = if no_activate {
                style | WS_EX_NOACTIVATE
            } else {
                style & !WS_EX_NOACTIVATE
            };
            if next != style {
                SetWindowLongPtrW(hwnd as HWND, GWL_EXSTYLE, next);
            }
        }
    }

    /// 编辑模式：让菜单窗口出现在**任务栏**（可从别的窗口点回来），标题显示成
    /// 「菜单编辑模式」；`on=false` 恢复成工具窗（不进任务栏、按设置决定不抢焦点）。
    ///
    /// GPUI 的 `WindowKind::PopUp` 带 `WS_EX_TOOLWINDOW`，天生不进任务栏。
    /// 这里改成 `WS_EX_APPWINDOW` 并摘掉 `WS_EX_NOACTIVATE`（否则任务栏点了也不激活）；
    /// 改完样式在同一个调用栈里隐藏再显示一次，任务栏按钮才会立刻跟着出现 / 消失。
    /// 让 `hwnd` 归 `owner` 所有（WS_EX 之外的窗口从属关系）：
    /// 从属窗永远压在宿主窗上面、随宿主最小化，切换程序时不会盖到别的程序头上。
    pub fn set_window_owner(hwnd: isize, owner: isize) {
        use windows_sys::Win32::UI::WindowsAndMessaging::{
            SetWindowLongPtrW, GWLP_HWNDPARENT,
        };
        if hwnd == 0 || owner == 0 || !window_alive(hwnd) || !window_alive(owner) {
            return;
        }
        unsafe {
            SetWindowLongPtrW(hwnd as HWND, GWLP_HWNDPARENT, owner);
        }
    }

    pub fn set_edit_taskbar(hwnd: isize, on: bool, title: &str, no_activate: bool) {
        use windows_sys::Win32::UI::WindowsAndMessaging::{
            GetWindowLongPtrW, SetWindowLongPtrW, SetWindowTextW, ShowWindow, GWL_EXSTYLE,
            SW_HIDE, SW_SHOWNOACTIVATE,
        };
        const WS_EX_TOOLWINDOW: isize = 0x0000_0080;
        const WS_EX_APPWINDOW: isize = 0x0004_0000;
        const WS_EX_NOACTIVATE: isize = 0x0800_0000;
        if hwnd == 0 {
            return;
        }
        unsafe {
            let hwnd = hwnd as HWND;
            let style = GetWindowLongPtrW(hwnd, GWL_EXSTYLE);
            let next = if on {
                (style & !(WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE)) | WS_EX_APPWINDOW
            } else {
                (style & !WS_EX_APPWINDOW)
                    | WS_EX_TOOLWINDOW
                    | if no_activate { WS_EX_NOACTIVATE } else { 0 }
            };
            if next != style {
                SetWindowLongPtrW(hwnd, GWL_EXSTYLE, next);
            }
            let wide: Vec<u16> = title.encode_utf16().chain(std::iter::once(0)).collect();
            SetWindowTextW(hwnd, wide.as_ptr());
            // 样式改了不会立刻反映到任务栏：藏一下再亮出来
            ShowWindow(hwnd, SW_HIDE);
            ShowWindow(hwnd, SW_SHOWNOACTIVATE);
        }
        // exe 里虽然嵌了图标资源，但 GPUI 建窗时没给窗口挂图标（弹窗类窗口在任务栏
        // 上就是一块白板）：这里把内置的 RA 图标按大/小两枚设到窗口上
        if on {
            set_window_icon(hwnd);
        }
    }

    /// 让一扇窗口「暂时不能点」（弹确认框时把设置页冻住）。
    pub fn enable_window(hwnd: isize, enabled: bool) {
        // EnableWindow 这个 feature 没开，自己声明（user32）
        #[link(name = "user32")]
        extern "system" {
            fn EnableWindow(hwnd: *mut std::ffi::c_void, enable: i32) -> i32;
        }
        if hwnd == 0 {
            return;
        }
        unsafe {
            EnableWindow(hwnd as *mut std::ffi::c_void, if enabled { 1 } else { 0 });
        }
    }

    /// 用默认浏览器打开一个网址（更新提示用）。
    pub fn open_url(url: &str) {
        use windows_sys::Win32::UI::Shell::ShellExecuteW;
        use windows_sys::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
        let wide = |text: &str| -> Vec<u16> {
            text.encode_utf16().chain(std::iter::once(0)).collect()
        };
        unsafe {
            ShellExecuteW(
                std::ptr::null_mut(),
                wide("open").as_ptr(),
                wide(url).as_ptr(),
                std::ptr::null(),
                std::ptr::null(),
                SW_SHOWNORMAL,
            );
        }
    }

    /// 打开一个文件夹：配了第三方文件管理器就用它，否则交给资源管理器。
    /// 把一行命令拆成「程序 + 参数」。引号里的空格不算分隔。
    ///
    /// `"D:////软件////Directory Opus////dopusrt.exe" /acmd go path="C:////a b"` →
    /// (`D:////软件////Directory Opus\\dopusrt.exe`, [`/acmd`, `go`, `path=C:////a b`])
    pub fn split_command_line(line: &str) -> Option<(String, Vec<String>)> {
        let line = line.trim();
        if line.is_empty() {
            return None;
        }
        let mut chars = line.chars().peekable();
        let mut program = String::new();
        if line.starts_with('"') {
            chars.next();
            for ch in chars.by_ref() {
                if ch == '"' {
                    break;
                }
                program.push(ch);
            }
        } else {
            // 没有引号：遇到第一个能执行的后缀为止（路径里可能有空格）
            let lower = line.to_ascii_lowercase();
            let mut cut = None;
            for extension in [".exe", ".com", ".bat", ".cmd", ".msi", ".lnk"] {
                if let Some(position) = lower.find(extension) {
                    let end = position + extension.len();
                    if line[end..].is_empty() || line[end..].starts_with(' ') {
                        cut = Some(end);
                        break;
                    }
                }
            }
            let cut = cut.or_else(|| line.find(' ')).unwrap_or(line.len());
            program = line[..cut].to_string();
            chars = line[cut..].chars().peekable();
        }
        let rest: String = chars.collect();
        let mut args: Vec<String> = Vec::new();
        let mut current = String::new();
        let mut in_quote = false;
        for ch in rest.chars() {
            match ch {
                '"' => in_quote = !in_quote,
                ' ' | '\t' if !in_quote => {
                    if !current.is_empty() {
                        args.push(std::mem::take(&mut current));
                    }
                }
                _ => current.push(ch),
            }
        }
        if !current.is_empty() {
            args.push(current);
        }
        Some((program.trim().to_string(), args))
    }

    /// 拆出「程序」和**原样的参数串**（引号、`path=` 这些都保持用户写的形状）。
    pub fn split_command_raw(line: &str) -> Option<(String, String)> {
        let line = line.trim();
        if line.is_empty() {
            return None;
        }
        if let Some(rest) = line.strip_prefix('"') {
            let end = rest.find('"')?;
            return Some((rest[..end].to_string(), rest[end + 1..].to_string()));
        }
        let lower = line.to_ascii_lowercase();
        for extension in [".exe", ".com", ".bat", ".cmd", ".msi", ".lnk"] {
            if let Some(position) = lower.find(extension) {
                let end = position + extension.len();
                if line[end..].is_empty() || line[end..].starts_with(' ') {
                    return Some((line[..end].to_string(), line[end..].to_string()));
                }
            }
        }
        match line.find(' ') {
            Some(index) => Some((line[..index].to_string(), line[index..].to_string())),
            None => Some((line.to_string(), String::new())),
        }
    }

    /// 跑一条自定义命令行（`win.open-folder` 的第三方文件管理器就靠它）。
    ///
    /// 参数部分**原样**交给系统（`raw_arg`），不做 argv 拆分：
    /// Directory Opus 的 `/acmd go … path="C://a b"` 是它自己解析的语法，
    /// 拆成 argv 再拼回去时 `path=` 会被当成「相对路径」，Opus 就去解析
    /// `它自己目录\path=C://…`（用户实测的错）。原样传就和在 cmd 里跑一致。
    pub fn run_command(line: &str) -> Result<(), String> {
        let Some((program, rest)) = split_command_raw(line) else {
            return Err("命令是空的".into());
        };
        if program.trim().is_empty() {
            return Err("命令是空的".into());
        }
        use std::os::windows::process::CommandExt;
        let mut command = std::process::Command::new(program.trim());
        if !rest.trim().is_empty() {
            command.raw_arg(rest.trim_start());
        }
        command
            .spawn()
            .map(|_| ())
            .map_err(|err| format!("启动失败：{err}"))
    }

    pub fn open_folder(path: &str) {
        let template = crate::settings::read(|settings| settings.folder_opener.clone());
        let path = path.to_string();
        // **不能在调用方（GPUI 点击回调）里同步开**：`ShellExecuteW("open", 文件夹)`
        // 在默认资源管理器（Win10 的 Explorer / DDE）上会自己泵消息、等外壳回应，
        // 在 GPUI 事件回调里同步跑会把消息重入到正在 update 的视图 / App，
        // 表现就是群友反馈的「点打开配置目录 / 打开备份目录 卡住后闪退」（有
        // Directory Opus 接管外壳的机器不经过那条路，所以本地不复现）。
        // 设置里的「打开文件夹程序」模板先在主线程读好，实际启动丢到后台线程。
        let _ = std::thread::Builder::new()
            .name("runany-open-folder".into())
            .spawn(move || open_folder_detached(&path, &template));
    }

    /// `open_folder` 的后台线程部分：不再碰 GPUI / 设置线程本地状态。
    fn open_folder_detached(path: &str, template: &str) {
        let template = template.trim();
        if !template.is_empty() {
            // 占位符换成路径，**带引号**（路径里有空格时不能裸拼）
            let quoted = format!("\"{path}\"");
            let command = template
                .replace("{path}", &quoted)
                .replace("{folder}", &quoted)
                .replace("{dir}", &quoted);
            let parts = split_command_line_lenient(&command);
            if let Some((program, args)) = parts.split_first() {
                let mut cmd = std::process::Command::new(program);
                cmd.args(args);
                #[cfg(windows)]
                {
                    use std::os::windows::process::CommandExt;
                    cmd.creation_flags(0x0800_0000);
                }
                // 起不来（路径写错 / 程序没装）就退回系统默认，别什么都不发生
                if cmd.spawn().is_ok() {
                    return;
                }
            }
        }
        // 兜底：交给系统的「打开」动作 —— 装了 Directory Opus 这类接管资源管理器的
        // 工具时，走的是用户自己的默认文件管理器，而不是写死 explorer.exe
        use windows_sys::Win32::System::Com::{
            CoInitializeEx, CoUninitialize, COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE,
        };
        use windows_sys::Win32::UI::Shell::ShellExecuteW;
        use windows_sys::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
        let wide = |text: &str| -> Vec<u16> {
            text.encode_utf16().chain(std::iter::once(0)).collect()
        };
        unsafe {
            let hr = CoInitializeEx(
                std::ptr::null_mut(),
                (COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE) as u32,
            );
            ShellExecuteW(
                std::ptr::null_mut(),
                wide("open").as_ptr(),
                wide(path).as_ptr(),
                std::ptr::null(),
                std::ptr::null(),
                SW_SHOWNORMAL,
            );
            if hr >= 0 {
                CoUninitialize();
            }
        }
    }

    /// 解析「程序 + 参数」的一行命令。
    ///
    /// 和 `split_whitespace` 的区别：认识引号（含**中文引号**）。
    /// 用户把"打开文件夹的程序"写成 `"C:\Program Files\X\x.exe" "{path}"`
    /// 或者用中文引号包路径时，按空格硬拆会把路径截断，OpenFolder 就报
    /// 「文件名、目录名或卷标语法不正确」。
    fn split_command_line_lenient(line: &str) -> Vec<String> {
        let mut out: Vec<String> = Vec::new();
        let mut cur = String::new();
        let mut quote: Option<char> = None;
        for ch in line.chars() {
            match quote {
                Some(q) => {
                    if ch == q {
                        quote = None;
                    } else if ch == '”' && q == '“' || ch == '’' && q == '‘' {
                        quote = None;
                    } else {
                        cur.push(ch);
                    }
                }
                None => match ch {
                    '"' | '\'' => quote = Some(ch),
                    '“' | '‘' => quote = Some(ch),
                    '”' | '’' => {}
                    c if c.is_whitespace() => {
                        if !cur.is_empty() {
                            out.push(std::mem::take(&mut cur));
                        }
                    }
                    c => cur.push(c),
                },
            }
        }
        if !cur.is_empty() {
            out.push(cur);
        }
        out
    }

    /// 用资源管理器打开某个文件所在的文件夹并选中它。
    pub fn open_file_location(path: &str) {
        use windows_sys::Win32::UI::Shell::ShellExecuteW;
        use windows_sys::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
        let wide = |text: &str| -> Vec<u16> {
            text.encode_utf16().chain(std::iter::once(0)).collect()
        };
        unsafe {
            ShellExecuteW(
                std::ptr::null_mut(),
                wide("open").as_ptr(),
                wide("explorer.exe").as_ptr(),
                wide(&format!("/select,\"{path}\"")).as_ptr(),
                std::ptr::null(),
                SW_SHOWNORMAL,
            );
        }
    }

    pub fn window_work_area(hwnd: isize) -> Option<(i32, i32, i32, i32)> {
        use windows_sys::Win32::Graphics::Gdi::{
            GetMonitorInfoW, MonitorFromWindow, MONITORINFO, MONITOR_DEFAULTTONEAREST,
        };
        if hwnd == 0 {
            return None;
        }
        unsafe {
            let monitor = MonitorFromWindow(hwnd as HWND, MONITOR_DEFAULTTONEAREST);
            if monitor.is_null() {
                return None;
            }
            let mut info: MONITORINFO = std::mem::zeroed();
            info.cbSize = std::mem::size_of::<MONITORINFO>() as u32;
            if GetMonitorInfoW(monitor, &mut info) == 0 {
                return None;
            }
            let rect = info.rcWork;
            Some((
                rect.left,
                rect.top,
                rect.right - rect.left,
                rect.bottom - rect.top,
            ))
        }
    }

    /// 关掉显示器（只关屏，不动电源状态）。
    pub fn monitor_off() {
        use windows_sys::Win32::UI::WindowsAndMessaging::{
            SendMessageTimeoutW, HWND_BROADCAST, SMTO_ABORTIFHUNG, WM_SYSCOMMAND,
        };
        /// 显示器省电
        const SC_MONITORPOWER: usize = 0xF170;
        /// 2 = 关
        const MONITOR_OFF: usize = 2;
        let mut result: usize = 0;
        unsafe {
            SendMessageTimeoutW(
                HWND_BROADCAST,
                WM_SYSCOMMAND,
                SC_MONITORPOWER,
                MONITOR_OFF as isize,
                SMTO_ABORTIFHUNG,
                200,
                &mut result,
            );
        }
    }

    /// 清空回收站（不弹确认、不显示进度、不出声）。
    pub fn empty_recycle_bin() -> Result<(), String> {
        use windows_sys::Win32::UI::Shell::SHEmptyRecycleBinW;
        const SHERB_NOCONFIRMATION: u32 = 0x1;
        const SHERB_NOPROGRESSUI: u32 = 0x2;
        const SHERB_NOSOUND: u32 = 0x4;
        let code = unsafe {
            SHEmptyRecycleBinW(
                std::ptr::null_mut(),
                std::ptr::null(),
                SHERB_NOCONFIRMATION | SHERB_NOPROGRESSUI | SHERB_NOSOUND,
            )
        };
        // S_OK 或「本来就是空的」（0x8000FFFF）都算成功
        if code == 0 || code == 0x8000_FFFFu32 as i32 {
            Ok(())
        } else {
            Err(format!("清空回收站失败（0x{code:08x}）"))
        }
    }

    /// 注册表里 `.ahk` 的打开方式 —— 也就是 AutoHotkey 解释器路径。
    pub fn ahk_from_registry() -> Option<String> {
        use windows_sys::Win32::System::Registry::{
            RegGetValueW, HKEY_CLASSES_ROOT, RRF_RT_REG_SZ,
        };
        let key: Vec<u16> = "AutoHotkeyScript\\shell\\open\\command\0".encode_utf16().collect();
        let value: Vec<u16> = "\0".encode_utf16().collect();
        let mut buffer = vec![0u16; 1024];
        let mut size = (buffer.len() * 2) as u32;
        let status = unsafe {
            RegGetValueW(
                HKEY_CLASSES_ROOT,
                key.as_ptr(),
                value.as_ptr(),
                RRF_RT_REG_SZ,
                std::ptr::null_mut(),
                buffer.as_mut_ptr().cast(),
                &mut size,
            )
        };
        if status != 0 {
            return None;
        }
        let text = String::from_utf16_lossy(&buffer);
        let text = text.trim_end_matches('\0').trim();
        // `"C://Program Files//AutoHotkey//v2//AutoHotkey64.exe" "%1"`
        let path = if let Some(rest) = text.strip_prefix('"') {
            rest.split('"').next()?.to_string()
        } else {
            text.split_whitespace().next()?.to_string()
        };
        (!path.is_empty()).then_some(path)
    }

    /// 现在的「输入目标」= 前台窗口 + 它里面拿着键盘焦点的那个控件。
    ///
    /// 热字符串的缓冲区跟着它走：目标一换就清空。返回值能直接比较，
    /// 调用方每次按键比一下就行（比自己拼字符串便宜得多）。
    pub fn input_target() -> (isize, isize) {
        use windows_sys::Win32::UI::WindowsAndMessaging::{GetGUIThreadInfo, GUITHREADINFO};
        let fg = foreground_window();
        if fg == 0 {
            return (0, 0);
        }
        let thread = unsafe { GetWindowThreadProcessId(fg as HWND, std::ptr::null_mut()) };
        if thread == 0 {
            return (fg, fg);
        }
        unsafe {
            let mut info: GUITHREADINFO = std::mem::zeroed();
            info.cbSize = std::mem::size_of::<GUITHREADINFO>() as u32;
            if GetGUIThreadInfo(thread, &mut info) == 0 || info.hwndFocus.is_null() {
                return (fg, fg);
            }
            // 有的程序（自绘控件、部分浏览器）报不出焦点控件，退回前台窗口本身
            (fg, info.hwndFocus as isize)
        }
    }

    /// 输入框里的光标字符位置（`EM_GETSEL` 的起点）。
    ///
    /// 热字符串用它来「量」触发词到底在屏幕上产生了几个字符：记下打第一个键时的
    /// 光标位置，命中时再读一次，差值就是**真实**上屏的字符数 —— 不管输入法把
    /// `win` 原样上屏（3 个字）还是换成了候选词（1 个字），这个数都准。
    ///
    /// 问不出来（自绘控件、浏览器、有选中内容、目标卡死）时返回 `None`，
    /// 调用方退回按物理键推算的老办法。
    pub fn caret_index(hwnd: isize) -> Option<usize> {
        use windows_sys::Win32::UI::WindowsAndMessaging::{
            SendMessageTimeoutW, SMTO_ABORTIFHUNG, SMTO_BLOCK,
        };
        /// `EM_GETSEL`：返回值的低字 = 起点，高字 = 终点
        const EM_GETSEL: u32 = 0x00B0;
        if hwnd == 0 {
            return None;
        }
        let mut result: usize = 0;
        let ok = unsafe {
            SendMessageTimeoutW(
                hwnd as HWND,
                EM_GETSEL,
                0,
                0,
                SMTO_ABORTIFHUNG | SMTO_BLOCK,
                20,
                &mut result,
            )
        };
        if ok == 0 {
            return None;
        }
        let start = result & 0xFFFF;
        let end = (result >> 16) & 0xFFFF;
        // 有选中内容时分不清光标在头还是尾，这种时候不猜
        if start != end {
            return None;
        }
        Some(start)
    }

    /// 某个窗口属于哪个进程（用来判断「前台是不是我们自己」）。
    pub fn window_process_id(hwnd: isize) -> u32 {
        let mut pid = 0u32;
        unsafe { GetWindowThreadProcessId(hwnd as HWND, &mut pid) };
        pid
    }

    /// 窗口类名（`Chrome_WidgetWin_1`、`TXGuiFoundation`、`Button` 这些）。
    pub fn window_class(hwnd: isize) -> String {
        if hwnd == 0 {
            return String::new();
        }
        let mut buf = [0u16; 256];
        let len = unsafe { GetClassNameW(hwnd as HWND, buf.as_mut_ptr(), buf.len() as i32) };
        if len <= 0 {
            return String::new();
        }
        String::from_utf16_lossy(&buf[..len as usize])
    }

    /// 某个窗口的现场（exe / 路径 / 标题 / 类名 + 光标下控件类名）。
    ///
    /// 光标下控件那几项和「窗口自己」无关，永远是**此刻鼠标底下**的那个 ——
    /// 条件里写 `ctrl:Button` 指的是「按快捷键时鼠标停在哪」，不是「窗口的」。
    ///
    /// `mouse` = 还要不要顺带取「鼠标底下那扇窗口」的现场（条件里写了 `mouse.`
    /// 才需要）。取一次要开进程句柄、读标题，比取活动窗口贵，所以按需才做。
    fn context_of(hwnd: isize, mouse: bool) -> crate::when::Context {
        let ctrl = window_at_cursor();
        // 光标下那个控件属于哪扇窗口（`WindowFromPoint` 给的是最里层控件，
        // 往上找到顶层才知道它是不是活动窗口里的）
        let ctrl_root = unsafe { GetAncestor(ctrl as HWND, GA_ROOT) as isize };
        let ctrl_root = if ctrl_root != 0 { ctrl_root } else { ctrl };
        // `ctrl:` 只算「活动窗口里、光标底下那个控件」：鼠标停在别的窗口上时，
        // 活动窗口根本谈不上「光标下控件」，留空（要判「不在」就写 `!ctrl:…`）
        let active_ctrl = if hwnd != 0 && ctrl_root == hwnd {
            window_class(ctrl)
        } else {
            String::new()
        };
        let mut ctx = crate::when::Context {
            exe: process_name_of_window(hwnd).unwrap_or_default(),
            path: process_path_of_window(hwnd).unwrap_or_default(),
            title: window_title(hwnd),
            class: window_class(hwnd),
            ctrl_class: active_ctrl,
            ..Default::default()
        };
        if mouse {
            // `WindowFromPoint` 给的是最里层那个控件（按钮、输入框），条件的
            // 「标题 / 类名」要的是它所属的那扇顶层窗口
            let root = unsafe { GetAncestor(ctrl as HWND, GA_ROOT) as isize };
            let target = if root != 0 { root } else { ctrl };
            ctx.mouse_exe = process_name_of_window(target).unwrap_or_default();
            ctx.mouse_path = process_path_of_window(target).unwrap_or_default();
            ctx.mouse_title = window_title(target);
            ctx.mouse_class = window_class(target);
            // 鼠标那扇窗口里、光标所在控件（最里层那个就是，不用再往上找）
            ctx.mouse_ctrl_class = window_class(ctrl);
        }
        ctx
    }

    /// 某个**指定**窗口的现场（「十字」拖过去取窗口信息用）。
    ///
    /// 和 [`preview_context`] 的区别：那个是猜的（前台 / 最近一个别人的窗口），
    /// 这个是用户在屏幕上亲手点中的那一个 —— 目标窗口哪怕藏在后面也能取。
    pub fn context_of_window(hwnd: isize) -> crate::when::Context {
        if hwnd == 0 {
            return crate::when::Context::default();
        }
        // `WindowFromPoint` 给的是最里层那个控件（按钮、输入框），
        // 条件里要的「标题 / 类名」是它所属的那扇窗口 —— 往上找到顶层
        let root = unsafe { GetAncestor(hwnd as HWND, GA_ROOT) as isize };
        context_of(if root != 0 { root } else { hwnd }, true)
    }

    /// 判断「生效条件」那一刻的前台现场。
    ///
    /// 全是不带等待的查询（`GetForegroundWindow` / `QueryFullProcessImageNameW` /
    /// `GetClassNameW`），几十微秒就回来 —— 因为它是在**钩子**里同步调的，
    /// 慢一点点，用户按下的每一个键都要跟着等。
    ///
    /// `mouse` 由调用方按条件决定（`Conditions::needs_mouse()`）：没写 `mouse.`
    /// 就不去碰鼠标窗口，省掉一次开进程句柄 + 读标题。
    pub fn input_context(mouse: bool) -> crate::when::Context {
        context_of(foreground_window(), mouse)
    }

    /// 配置界面上「现在的前台是什么」用的现场。
    ///
    /// 和 [`input_context`] 的区别：用户正盯着我们自己的窗口写字，前台当然是
    /// 我们自己 —— 那没有意义。这时候退回到「最近一个属于别人的前台窗口」
    /// （后台每 150ms 记一次，见 [`watch_foreground`]），也就是用户刚才待着的
    /// 那个程序。配置生效条件时，**那个**才是他脑子里想的「前台」。
    pub fn preview_context() -> crate::when::Context {
        let fg = foreground_window();
        let ours = std::process::id();
        if fg != 0 && window_process_id(fg) != ours {
            return context_of(fg, true);
        }
        let remembered = last_foreign_foreground();
        if remembered != 0 {
            return context_of(remembered, true);
        }
        // 一个「别人的」窗口都没见过（刚启动就开了配置窗口）：宁可空着，
        // 也不要把我们自己的窗口当成前台 —— 那会让用户以为条件写错了
        crate::when::Context::default()
    }

    /// 某个窗口所属进程的 exe 完整路径（拿不到就是 `None`）。
    pub fn process_path_of_window(hwnd: isize) -> Option<String> {
        use windows_sys::Win32::System::Threading::{
            OpenProcess, QueryFullProcessImageNameW, PROCESS_QUERY_LIMITED_INFORMATION,
        };
        if hwnd == 0 {
            return None;
        }
        let pid = window_process_id(hwnd);
        if pid == 0 {
            return None;
        }
        unsafe {
            let process = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
            if process.is_null() {
                return None;
            }
            let mut buffer = [0u16; 1024];
            let mut length = buffer.len() as u32;
            let ok = QueryFullProcessImageNameW(process, 0, buffer.as_mut_ptr(), &mut length);
            let _ = CloseHandle(process);
            if ok == 0 {
                return None;
            }
            Some(String::from_utf16_lossy(&buffer[..length as usize]))
        }
    }

    /// 某个窗口所属进程的 exe 文件名（小写，比如 `dnf.exe`）。
    ///
    /// 「禁用应用」名单按它比对：用户填的是 exe 名，不是完整路径 ——
    /// 换个安装目录也照样认得出来。
    pub fn process_name_of_window(hwnd: isize) -> Option<String> {
        let path = process_path_of_window(hwnd)?;
        path.rsplit(['\\', '/'])
            .next()
            .filter(|name| !name.is_empty())
            .map(|name| name.to_lowercase())
    }

    /// 前台窗口所属进程的 exe 名（小写）。
    pub fn foreground_process_name() -> Option<String> {
        let hwnd = unsafe { GetForegroundWindow() };
        process_name_of_window(hwnd as isize)
    }


    /// 屏幕坐标 (x, y) 底下的窗口是不是指定的那一扇（拖拽落点判断）。
    /// 结束掉**同名的其它实例**（同一个 exe），返回结束了几个。
    ///
    /// 单实例用：用户再点一次 exe / 快捷方式时，把老的那个关掉再接管 ——
    /// 否则托盘里会挂两个图标，热键也会互相抢。
    pub fn kill_other_instances() -> usize {
        use windows_sys::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE};
        use windows_sys::Win32::System::Diagnostics::ToolHelp::{
            CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W,
            TH32CS_SNAPPROCESS,
        };
        use windows_sys::Win32::System::Threading::{
            OpenProcess, TerminateProcess, PROCESS_TERMINATE,
        };

        let Ok(me) = std::env::current_exe() else {
            return 0;
        };
        let Some(name) = me.file_name().map(|name| name.to_string_lossy().to_string()) else {
            return 0;
        };
        let ours = std::process::id();
        let mut killed = 0usize;
        unsafe {
            let snapshot = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
            if snapshot == INVALID_HANDLE_VALUE {
                return 0;
            }
            let mut entry: PROCESSENTRY32W = std::mem::zeroed();
            entry.dwSize = std::mem::size_of::<PROCESSENTRY32W>() as u32;
            let mut ok = Process32FirstW(snapshot, &mut entry);
            while ok != 0 {
                if entry.th32ProcessID != ours {
                    let end = entry
                        .szExeFile
                        .iter()
                        .position(|unit| *unit == 0)
                        .unwrap_or(entry.szExeFile.len());
                    let other = String::from_utf16_lossy(&entry.szExeFile[..end]);
                    if other.eq_ignore_ascii_case(&name) {
                        let handle = OpenProcess(PROCESS_TERMINATE, 0, entry.th32ProcessID);
                        if !handle.is_null() {
                            if TerminateProcess(handle, 0) != 0 {
                                killed += 1;
                            }
                            let _ = CloseHandle(handle);
                        }
                    }
                }
                ok = Process32NextW(snapshot, &mut entry);
            }
            let _ = CloseHandle(snapshot);
        }
        killed
    }

    // ---- WinHTTP：检查更新 ----
    //
    // 不引第三方 HTTP 库：WinHTTP 是系统自带的，编译进 exe 的体积几乎为零，
    // 也不用担心又多一棵依赖树（这个项目对体积敏感）。

    /// 发一个 GET，返回 (状态码, 正文)。失败给一句能看懂的话。
    pub fn http_get(url: &str, timeout_ms: u32) -> Result<(u16, String), String> {
        let (status, bytes, _) = http_get_full(url, timeout_ms, 2 * 1024 * 1024)?;
        Ok((status, String::from_utf8_lossy(&bytes).into_owned()))
    }

    /// 和 [`http_get`] 一样走 WinHTTP，但返回**原始字节**（抓网站图标用），
    /// 并限制最大响应体，避免被一个超大文件拖住。
    pub fn http_get_bytes(
        url: &str,
        timeout_ms: u32,
        max_bytes: usize,
    ) -> Result<(u16, Vec<u8>), String> {
        let (status, bytes, _) = http_get_full(url, timeout_ms, max_bytes)?;
        Ok((status, bytes))
    }

    /// 同 [`http_get_bytes`]，额外带回 `Content-Type` 响应头（抓网页标题时用来判断字符集）。
    pub fn http_get_with_type(
        url: &str,
        timeout_ms: u32,
        max_bytes: usize,
    ) -> Result<(u16, Vec<u8>, String), String> {
        http_get_full(url, timeout_ms, max_bytes)
    }

    fn http_get_full(
        url: &str,
        timeout_ms: u32,
        max_bytes: usize,
    ) -> Result<(u16, Vec<u8>, String), String> {
        http_request_impl(url, "GET", "", None, timeout_ms, max_bytes)
    }

    /// 通用 HTTP 请求（扩展的 `runany.fetch` 用）：支持 GET / POST / PUT / DELETE / PATCH，
    /// `headers` 是 `键: 值\r\n键2: 值2\r\n` 这种原文；`body` 作为请求体。
    pub fn http_request(
        url: &str,
        method: &str,
        headers: &str,
        body: Option<&[u8]>,
        timeout_ms: u32,
        max_bytes: usize,
    ) -> Result<(u16, Vec<u8>, String), String> {
        http_request_impl(url, method, headers, body, timeout_ms, max_bytes)
    }

    fn http_request_impl(
        url: &str,
        method: &str,
        extra_headers: &str,
        body: Option<&[u8]>,
        timeout_ms: u32,
        max_bytes: usize,
    ) -> Result<(u16, Vec<u8>, String), String> {
        let trimmed = url.trim();
        let (secure, rest) = if let Some(rest) = trimmed.strip_prefix("https://") {
            (true, rest)
        } else if let Some(rest) = trimmed.strip_prefix("http://") {
            (false, rest)
        } else if let Some(rest) = trimmed.strip_prefix("HTTPS://") {
            (true, rest)
        } else if let Some(rest) = trimmed.strip_prefix("HTTP://") {
            (false, rest)
        } else {
            return Err("只支持 http/https".to_string());
        };
        let rest = rest.split('#').next().unwrap_or(rest);
        let (host_port, path) = match rest.split_once('/') {
            Some((host, path)) => (host, format!("/{path}")),
            None => (rest, "/".to_string()),
        };
        if host_port.is_empty() {
            return Err("URL 里没有主机名".to_string());
        }
        // 主机可能带端口（`localhost:8080`）
        let (host, port) = match host_port.rsplit_once(':') {
            Some((name, port))
                if !name.is_empty()
                    && !port.is_empty()
                    && port.chars().all(|ch| ch.is_ascii_digit()) =>
            {
                (name, port.parse::<u16>().unwrap_or(if secure { 443 } else { 80 }))
            }
            _ => (host_port, if secure { 443 } else { 80 }),
        };
        if host.is_empty() {
            return Err("URL 里没有主机名".to_string());
        }

        fn wide(text: &str) -> Vec<u16> {
            text.encode_utf16().chain(std::iter::once(0)).collect()
        }
        let agent_wide = wide("Mozilla/5.0 (Windows NT 10.0; Win64; x64) RunAny_RS");
        let host_wide = wide(host);
        let verb = {
            let upper = method.trim().to_ascii_uppercase();
            match upper.as_str() {
                "GET" | "POST" | "PUT" | "DELETE" | "PATCH" | "HEAD" | "OPTIONS" => upper,
                _ => "GET".to_string(),
            }
        };
        let verb_wide = wide(&verb);
        let path_wide = wide(&path);
        let extra_trim = extra_headers.trim();
        let has_ua = extra_trim
            .to_ascii_lowercase()
            .lines()
            .any(|line| line.trim_start().starts_with("user-agent:"));
        let mut all_headers = String::new();
        if !has_ua {
            all_headers.push_str(
                "User-Agent: Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/126.0 Safari/537.36 RunAny_RS\r\n",
            );
        }
        all_headers.push_str(
            "Accept: text/html,application/xhtml+xml,application/json,image/*,*/*;q=0.8\r\n\
             Accept-Language: zh-CN,zh;q=0.9,en;q=0.6\r\n",
        );
        if !extra_trim.is_empty() {
            all_headers.push_str(extra_trim);
            if !all_headers.ends_with("\r\n") {
                all_headers.push_str("\r\n");
            }
        }
        let headers_wide = wide(&all_headers);

        unsafe {
            // 4 = WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY：走系统代理设置
            let session = WinHttpOpen(
                agent_wide.as_ptr(),
                4,
                std::ptr::null(),
                std::ptr::null(),
                0,
            );
            if session.is_null() {
                return Err("WinHTTP 初始化失败".to_string());
            }
            let timeout = timeout_ms.min(30_000) as i32;
            let _ = WinHttpSetTimeouts(session, timeout, timeout, timeout, timeout);
            // 允许自动跟随重定向（含跨域）：Gitee 的 raw / 附件下载都会 302 到带签名的临时地址。
            let redirect_policy: u32 = 3; // WINHTTP_OPTION_REDIRECT_POLICY_ALWAYS
            let _ = WinHttpSetOption(
                session,
                88, // WINHTTP_OPTION_REDIRECT_POLICY
                &redirect_policy as *const u32 as *const _,
                std::mem::size_of::<u32>() as u32,
            );
            // 自动解压 gzip / deflate：不少网站（比如 B 站）不管 Accept-Encoding 都会回压缩体，
            // 不解压拿到的是二进制，标题自然抓不到。Option 118；老系统不支持时忽略。
            let decompress: u32 = 1 | 2; // WINHTTP_DECOMPRESSION_FLAG_GZIP | DEFLATE
            let _ = WinHttpSetOption(
                session,
                118, // WINHTTP_OPTION_DECOMPRESSION
                &decompress as *const u32 as *const _,
                std::mem::size_of::<u32>() as u32,
            );

            let connect = WinHttpConnect(session, host_wide.as_ptr(), port, 0);
            if connect.is_null() {
                let _ = WinHttpCloseHandle(session);
                return Err("连不上服务器（网络不通？）".to_string());
            }

            let request = WinHttpOpenRequest(
                connect,
                verb_wide.as_ptr(),
                path_wide.as_ptr(),
                std::ptr::null(),
                std::ptr::null(),
                std::ptr::null(),
                if secure { 0x0080_0000 } else { 0 }, // WINHTTP_FLAG_SECURE
            );
            if request.is_null() {
                let _ = WinHttpCloseHandle(connect);
                let _ = WinHttpCloseHandle(session);
                return Err("建不起请求".to_string());
            }
            // 有的系统版本只认请求句柄上的这个选项，两边都设一下
            let _ = WinHttpSetOption(
                request,
                118,
                &decompress as *const u32 as *const _,
                std::mem::size_of::<u32>() as u32,
            );

            let (body_ptr, body_len) = match body {
                Some(bytes) if !bytes.is_empty() => {
                    (bytes.as_ptr() as *mut core::ffi::c_void, bytes.len() as u32)
                }
                _ => (std::ptr::null_mut(), 0),
            };
            let sent = WinHttpSendRequest(
                request,
                headers_wide.as_ptr(),
                u32::MAX, // -1：头部按 NUL 结尾算
                body_ptr,
                body_len,
                body_len,
                0,
            );
            let ok = sent != 0 && WinHttpReceiveResponse(request, std::ptr::null_mut()) != 0;

            let mut status: u32 = 0;
            let mut len = std::mem::size_of::<u32>() as u32;
            let _ = WinHttpQueryHeaders(
                request,
                19 | 0x2000_0000, // WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER
                std::ptr::null(),
                &mut status as *mut u32 as *mut _,
                &mut len,
                std::ptr::null_mut(),
            );

            // Content-Type（判断字符集：GBK 页面靠它 + <meta charset> 才能解对标题）
            let mut content_type = String::new();
            let mut ct_buf = [0u16; 256];
            let mut ct_len = (ct_buf.len() * 2) as u32;
            let ct_ok = WinHttpQueryHeaders(
                request,
                1, // WINHTTP_QUERY_CONTENT_TYPE
                std::ptr::null(),
                ct_buf.as_mut_ptr() as *mut _,
                &mut ct_len,
                std::ptr::null_mut(),
            );
            if ct_ok != 0 {
                let end = ct_buf
                    .iter()
                    .position(|&ch| ch == 0)
                    .unwrap_or(ct_buf.len());
                content_type = String::from_utf16_lossy(&ct_buf[..end]);
            }

            let mut body: Vec<u8> = Vec::new();
            if ok {
                loop {
                    let mut buffer = vec![0u8; 8192];
                    let mut read: u32 = 0;
                    let code = WinHttpReadData(
                        request,
                        buffer.as_mut_ptr() as *mut _,
                        buffer.len() as u32,
                        &mut read,
                    );
                    if code == 0 || read == 0 {
                        break;
                    }
                    body.extend_from_slice(&buffer[..read as usize]);
                    if body.len() > max_bytes {
                        body.truncate(max_bytes);
                        break;
                    }
                }
            }

            let _ = WinHttpCloseHandle(request);
            let _ = WinHttpCloseHandle(connect);
            let _ = WinHttpCloseHandle(session);

            if !ok {
                return Err("请求失败（网络不通或被拦）".to_string());
            }
            Ok((status as u16, body, content_type))
        }
    }

    /// 按指定代码页把一段字节解成字符串（GBK=936 / GB18030=54936 / Big5=950 …）。
    pub fn decode_codepage(bytes: &[u8], codepage: u32) -> Option<String> {
        use windows_sys::Win32::Globalization::MultiByteToWideChar;
        if bytes.is_empty() {
            return Some(String::new());
        }
        unsafe {
            let len = MultiByteToWideChar(
                codepage,
                0,
                bytes.as_ptr(),
                bytes.len() as i32,
                std::ptr::null_mut(),
                0,
            );
            if len <= 0 {
                return None;
            }
            let mut wide = vec![0u16; len as usize];
            let written = MultiByteToWideChar(
                codepage,
                0,
                bytes.as_ptr(),
                bytes.len() as i32,
                wide.as_mut_ptr(),
                len,
            );
            if written <= 0 {
                return None;
            }
            Some(String::from_utf16_lossy(&wide[..written as usize]))
        }
    }

    /// 光标位置（**物理**像素）。摆窗口用这个，别用逻辑坐标再乘回去 ——
    /// 175% 这种小数缩放下换算一次就够呛，换两次必错位。
    pub fn cursor_position_physical() -> Option<(i32, i32)> {
        use windows_sys::Win32::Foundation::POINT;
        use windows_sys::Win32::UI::WindowsAndMessaging::GetCursorPos;
        let mut point = POINT { x: 0, y: 0 };
        let ok = unsafe { GetCursorPos(&mut point) };
        (ok != 0).then_some((point.x, point.y))
    }

    /// 主屏尺寸（**物理**像素）。
    pub fn screen_size_physical() -> (i32, i32) {
        use windows_sys::Win32::UI::WindowsAndMessaging::{
            GetSystemMetrics, SM_CXSCREEN, SM_CYSCREEN,
        };
        unsafe { (GetSystemMetrics(SM_CXSCREEN), GetSystemMetrics(SM_CYSCREEN)) }
    }

    /// 这扇窗口**自己**的缩放比（96 DPI = 1.0）。
    ///
    /// 多显示器时各块屏的缩放可能不一样；提示窗口是在光标那块屏上建的，
    /// 拿主窗口的缩放去算尺寸就会错位、裁字。
    pub fn window_scale(hwnd: isize) -> Option<f32> {
        if hwnd == 0 {
            return None;
        }
        let dpi = unsafe { dpi_for_window(hwnd as HWND) };
        (dpi > 0).then(|| dpi as f32 / 96.0)
    }

    /// 开机以来经过的毫秒数（AHK 的 `A_TickCount` 同一个口径）。
    pub fn system_uptime_ms() -> u64 {
        use windows_sys::Win32::System::SystemInformation::GetTickCount64;
        unsafe { GetTickCount64() }
    }

    /// 当前进程是不是管理员权限（AHK 的 `A_IsAdmin`）。
    /// 光标底下那个输入框所属的进程是不是**提权**运行的。
    ///
    /// UIPI：非提权进程注入的按键/剪贴板操作会被系统直接丢弃，而且**不报错**。
    /// 表现就是「热字符串命中了、提示也弹了，但目标程序一个字都没变」——
    /// 目标程序以管理员运行时必现（记事本、某些编辑器、游戏启动器都是）。
    pub fn target_is_elevated() -> bool {
        use windows_sys::Win32::Foundation::{CloseHandle, HANDLE};
        use windows_sys::Win32::Security::{
            GetTokenInformation, TokenElevation, TOKEN_ELEVATION, TOKEN_QUERY,
        };
        use windows_sys::Win32::System::Threading::{
            GetCurrentProcessId, OpenProcess, OpenProcessToken, PROCESS_QUERY_LIMITED_INFORMATION,
        };
        let (top, _) = crate::win32::input_target();
        if top == 0 {
            return false;
        }
        unsafe {
            let mut pid = 0u32;
            windows_sys::Win32::UI::WindowsAndMessaging::GetWindowThreadProcessId(
                top as HWND,
                &mut pid,
            );
            if pid == 0 || pid == GetCurrentProcessId() {
                return false;
            }
            let process = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
            if process.is_null() {
                // 打不开 = 权限比我们高，基本可以认定是提权的
                return true;
            }
            let mut token: HANDLE = std::ptr::null_mut();
            let mut elevated = false;
            if OpenProcessToken(process, TOKEN_QUERY, &mut token) != 0 {
                let mut info = TOKEN_ELEVATION { TokenIsElevated: 0 };
                let mut size = 0u32;
                if GetTokenInformation(
                    token,
                    TokenElevation,
                    &mut info as *mut _ as *mut _,
                    std::mem::size_of::<TOKEN_ELEVATION>() as u32,
                    &mut size,
                ) != 0
                {
                    elevated = info.TokenIsElevated != 0;
                }
                let _ = CloseHandle(token);
            }
            let _ = CloseHandle(process);
            elevated
        }
    }

    pub fn is_elevated() -> bool {
        use windows_sys::Win32::Foundation::{CloseHandle, HANDLE};
        use windows_sys::Win32::Security::{GetTokenInformation, TokenElevation, TOKEN_ELEVATION, TOKEN_QUERY};
        use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};
        unsafe {
            let mut token: HANDLE = std::ptr::null_mut();
            if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) == 0 {
                return false;
            }
            let mut elevation = TOKEN_ELEVATION { TokenIsElevated: 0 };
            let mut size = std::mem::size_of::<TOKEN_ELEVATION>() as u32;
            let ok = GetTokenInformation(
                token,
                TokenElevation,
                &mut elevation as *mut _ as *mut _,
                size,
                &mut size,
            );
            let _ = CloseHandle(token);
            ok != 0 && elevation.TokenIsElevated != 0
        }
    }

    /// 光标底下是哪个窗口（拖动拾取「禁用应用」时用；松手那一刻问一次）。
    /// 当前所有进程的 exe 文件名（小写不保证，调用方自己比）。
    ///
    /// 用 `EnumProcesses` + `QueryFullProcessImageNameW`：前者拿 PID 列表，
    /// 后者取路径。打不开的进程（系统进程、更高权限的）直接跳过。
    pub fn running_process_names() -> Vec<String> {
        // psapi 的 EnumProcesses 这个 feature 也没开，自己声明
        #[link(name = "psapi")]
        extern "system" {
            fn EnumProcesses(ids: *mut u32, size: u32, needed: *mut u32) -> i32;
        }
        use windows_sys::Win32::System::Threading::{
            OpenProcess, QueryFullProcessImageNameW, PROCESS_QUERY_LIMITED_INFORMATION,
        };
        let mut pids = vec![0u32; 2048];
        let mut needed = 0u32;
        unsafe {
            if EnumProcesses(pids.as_mut_ptr(), (pids.len() * 4) as u32, &mut needed) == 0 {
                return Vec::new();
            }
            pids.truncate((needed / 4) as usize);
        }
        let mut names = Vec::new();
        for pid in pids {
            if pid == 0 {
                continue;
            }
            unsafe {
                let handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
                if handle.is_null() {
                    continue;
                }
                let mut buffer = vec![0u16; 1024];
                let mut size = buffer.len() as u32;
                if QueryFullProcessImageNameW(handle, 0, buffer.as_mut_ptr(), &mut size) != 0 {
                    let path = String::from_utf16_lossy(&buffer[..size as usize]);
                    if let Some(name) = path.rsplit(['\\', '/']).next() {
                        names.push(name.to_string());
                    }
                }
                let _ = windows_sys::Win32::Foundation::CloseHandle(handle);
            }
        }
        names
    }

    /// 按「标题包含 / 类名 / 进程名」找一扇可见窗口（找不到给 None）。
    pub fn find_window(kind: &str, needle: &str) -> Option<isize> {
        use windows_sys::Win32::UI::WindowsAndMessaging::{
            EnumWindows, GetClassNameW, GetWindowTextW, IsWindowVisible,
        };
        unsafe extern "system" fn each(
            hwnd: HWND,
            data: LPARAM,
        ) -> windows_sys::Win32::Foundation::BOOL {
            let (kind, needle, found) = &mut *(data as *mut (String, String, isize));
            if IsWindowVisible(hwnd) == 0 {
                return 1;
            }
            let matched = if kind == "title" {
                let mut buffer = vec![0u16; 512];
                let len = GetWindowTextW(hwnd, buffer.as_mut_ptr(), buffer.len() as i32);
                let text = String::from_utf16_lossy(&buffer[..len.max(0) as usize]);
                !text.is_empty() && text.to_lowercase().contains(needle.as_str())
            } else if kind == "class" {
                let mut buffer = vec![0u16; 256];
                let len = GetClassNameW(hwnd, buffer.as_mut_ptr(), buffer.len() as i32);
                let text = String::from_utf16_lossy(&buffer[..len.max(0) as usize]);
                text.to_lowercase().contains(needle.as_str())
            } else {
                process_path_of_window(hwnd as isize)
                    .map(|path| path.to_lowercase().contains(needle.as_str()))
                    .unwrap_or(false)
            };
            if matched {
                *found = hwnd as isize;
                return 0; // 找到就停
            }
            1
        }
        let needle_lower = needle.to_lowercase();
        let mut data = (kind.to_string(), needle_lower, 0isize);
        unsafe {
            EnumWindows(
                Some(each),
                &mut data as *mut (String, String, isize) as LPARAM,
            );
        }
        (data.2 != 0).then_some(data.2)
    }

    pub fn window_at_cursor() -> isize {
        let (x, y) = cursor_position();
        unsafe { WindowFromPoint(POINT { x, y }) as isize }
    }

    /// 「抓选中内容」该往哪个窗口发复制键。
    ///
    /// 平时就是前台窗口。但用**鼠标手势**触发快捷键时，手势工具往往自带一个
    /// 「分层 / 不抢激活 / 工具窗口」的画线浮层，热键按下的那一刻它就是前台 ——
    /// 往它身上发 Ctrl+C 什么也复制不到，用户看到的就是「手势触发抓不到，
    /// 手动按快捷键就正常」。
    ///
    /// 这种浮层一律当「不是真窗口」，改用**光标底下那个窗口**（`WindowFromPoint`
    /// 会跳过 `WS_EX_TRANSPARENT` 的穿透层），再取它所属的顶层窗口。
    pub fn selection_target() -> isize {
        const WS_EX_TRANSPARENT: isize = 0x0000_0020;
        const WS_EX_NOACTIVATE: isize = 0x0800_0000;
        let fg = foreground_window();
        let looks_like_overlay = |hwnd: isize| -> bool {
            if hwnd == 0 {
                return false;
            }
            let ex = unsafe { GetWindowLongPtrW(hwnd as HWND, GWL_EXSTYLE) } as isize;
            let layered = ex & (WS_EX_LAYERED as isize) != 0;
            let transparent = ex & WS_EX_TRANSPARENT != 0;
            let no_activate = ex & WS_EX_NOACTIVATE != 0;
            (layered && transparent) || no_activate
        };
        // 前台是我们自己的窗口（菜单 / 悬浮按钮 / 提示卡）时**不能**直接用它：
        // 往自家窗口发 Ctrl+C 等于什么都没选。这时退回到「最近一个别人家的前台」——
        // 这就是「菜单里点带 {selection} 的项却拿不到内容」的真正原因
        // （执行前重抓一次，光标还停在菜单上）。
        if fg != 0 && !looks_like_overlay(fg) && !window_is_self(fg) {
            return fg;
        }
        if is_desktop_window(fg) || window_is_self(fg) {
            let recent = RECENT_FOREGROUND.load(std::sync::atomic::Ordering::Relaxed);
            if recent != 0 && !window_is_self(recent) && !is_desktop_window(recent) && window_alive(recent) {
                return recent;
            }
        }
        let under = window_at_cursor();
        if under == 0 {
            return fg;
        }
        let root = unsafe { GetAncestor(under as HWND, GA_ROOT) as isize };
        let candidate = if root != 0 { root } else { under };
        // 光标底下是桌面 / 本程序自己：那就还是老老实实用前台窗口
        if candidate == 0 || is_desktop_window(candidate) || window_is_self(candidate) {
            return fg;
        }
        candidate
    }

    /// 这个窗口是不是本程序自己的（设置窗口 / 编辑窗口 / 弹出菜单 / 提示卡片）。
    pub fn window_is_self(hwnd: isize) -> bool {
        hwnd != 0 && window_process_id(hwnd) == std::process::id()
    }

    /// 光标底下是不是本程序自己的窗口。
    ///
    /// 悬停提示要在「鼠标移出菜单」时自己收起来，而 GPUI 的 `on_hover(false)`
    /// 在鼠标直接离开窗口时并不可靠 —— 这里用系统给的「光标下是哪个窗口」兜底。
    /// CapsLock 现在是不是**开启**状态（大写锁亮着）。
    ///
    /// `CapsLock` 是开关量，按不住，所以 `CapsLock+Q` 这种写法只能按「开关状态」判。
    pub fn caps_lock_on() -> bool {
        use windows_sys::Win32::UI::Input::KeyboardAndMouse::GetKeyState;
        const VK_CAPITAL: i32 = 0x14;
        unsafe { GetKeyState(VK_CAPITAL) & 1 != 0 }
    }

    /// 光标现在是不是落在这扇窗口（含其子窗口）里。
    pub fn cursor_in_window(hwnd: isize) -> bool {
        use windows_sys::Win32::UI::WindowsAndMessaging::{WindowFromPoint, GetAncestor, GA_ROOT};
        if hwnd == 0 {
            return false;
        }
        let (x, y) = cursor_position();
        unsafe {
            let under = WindowFromPoint(POINT { x, y });
            if under.is_null() {
                return false;
            }
            let root = GetAncestor(under, GA_ROOT);
            root as isize == hwnd
        }
    }

    pub fn cursor_over_self() -> bool {
        let (x, y) = cursor_position();
        unsafe {
            let hwnd = WindowFromPoint(POINT { x, y });
            window_is_self(hwnd as isize)
        }
    }

    /// 一个汉字的拼音首字母（`A`–`Z`）；不是汉字 / 查不到给 `None`。
    ///
    /// 用 GB2312 一级汉字**按拼音排序**这个特性：把字转成 GBK 码，再和 23 个
    /// 声母段的起始码比一下（经典的拼音首字母边界表；实测「安吧才的而发个和就
    /// 可了吗你哦批去人是他我想有在」全对）。只处理一级汉字区，二级汉字
    /// （0xD8A1 起，按部首排）没有拼音序，返回 `None` 交给后面的回退规则。
    pub fn pinyin_initial(ch: char) -> Option<char> {
        use windows_sys::Win32::Globalization::WideCharToMultiByte;
        if !('\u{4e00}'..='\u{9fff}').contains(&ch) {
            return None;
        }
        let mut wide = [0u16; 2];
        let wide_len = ch.encode_utf16(&mut wide).len() as i32;
        let mut bytes = [0u8; 4];
        let n = unsafe {
            WideCharToMultiByte(
                936,
                0,
                wide.as_ptr(),
                wide_len,
                bytes.as_mut_ptr(),
                4,
                std::ptr::null(),
                std::ptr::null_mut(),
            )
        };
        if n != 2 {
            return None;
        }
        let code = ((bytes[0] as u16) << 8) | bytes[1] as u16;
        const BOUNDS: [u16; 23] = [
            0xB0A1, 0xB0C5, 0xB2C1, 0xB4EE, 0xB6EA, 0xB7A2, 0xB8C1, 0xB9FE,
            0xBBF7, 0xBFA6, 0xC0AC, 0xC2E8, 0xC4C3, 0xC5B6, 0xC5BE, 0xC6DA,
            0xC8BB, 0xC8F6, 0xCBFA, 0xCDDA, 0xCEF4, 0xD1B9, 0xD4D1,
        ];
        // 没有 I / U / V 开头的拼音
        const LETTERS: &[u8] = b"ABCDEFGHJKLMNOPQRSTWXYZ";
        if code < BOUNDS[0] || code > 0xD7F9 {
            return None;
        }
        let mut index = 0usize;
        for (i, bound) in BOUNDS.iter().enumerate() {
            if code >= *bound {
                index = i;
            } else {
                break;
            }
        }
        LETTERS.get(index).map(|byte| *byte as char)
    }

    /// 本地时间（占位符 `{date}` / `{time}` 用；不引入 chrono，直接问系统）。
    pub fn local_time() -> super::LocalTime {
        let mut time = SYSTEMTIME {
            wYear: 0,
            wMonth: 0,
            wDayOfWeek: 0,
            wDay: 0,
            wHour: 0,
            wMinute: 0,
            wSecond: 0,
            wMilliseconds: 0,
        };
        unsafe { GetLocalTime(&mut time) };
        super::LocalTime {
            year: time.wYear,
            month: time.wMonth,
            day: time.wDay,
            hour: time.wHour,
            minute: time.wMinute,
            second: time.wSecond,
        }
    }

    // -----------------------------------------------------------------------
    // 扩展 JS API 用到的系统能力：通用文件对话框 / 剪贴板文件与图像 / 音频
    // -----------------------------------------------------------------------

    /// 通用「打开文件」对话框（扩展 `runany.dialog.openFile`）。
    ///
    /// `filter` 是 Windows 过滤器串（`"PNG 图片 (*.png)\0*.png\0所有文件 (*.*)\0*.*\0\0"`），
    /// `None` 用「所有文件」；`multiple` 允许按住 Ctrl 多选。取消返回空列表。
    pub fn pick_files_dialog_ex(
        title: &str,
        filter: Option<&str>,
        multiple: bool,
        initial_dir: Option<&str>,
    ) -> Vec<String> {
        let title = title.to_string();
        let filter = filter.map(|text| text.to_string());
        let initial = initial_dir.map(|text| text.to_string());
        in_dialog_thread(move || {
            pick_files_dialog_inner(&title, filter.as_deref(), multiple, initial.as_deref())
        })
        .map(|joined| joined.split('\n').filter(|line| !line.is_empty()).map(|line| line.to_string()).collect())
        .unwrap_or_default()
    }

    fn pick_files_dialog_inner(
        title: &str,
        filter: Option<&str>,
        multiple: bool,
        initial_dir: Option<&str>,
    ) -> Option<String> {
        use windows_sys::Win32::UI::Controls::Dialogs::{
            GetOpenFileNameW, OFN_ALLOWMULTISELECT, OFN_EXPLORER, OFN_FILEMUSTEXIST,
            OFN_HIDEREADONLY, OFN_NOCHANGEDIR, OFN_PATHMUSTEXIST, OPENFILENAMEW,
        };
        let default_filter = "所有文件 (*.*)\0*.*\0\0";
        let filter_text = filter.filter(|text| !text.is_empty()).unwrap_or(default_filter);
        // 调用方可能忘了双 NUL 结尾，这里补上
        let mut filter_units: Vec<u16> = filter_text.encode_utf16().collect();
        if !filter_units.ends_with(&[0]) {
            filter_units.push(0);
        }
        if !filter_units.ends_with(&[0, 0]) {
            filter_units.push(0);
        }
        let title_units: Vec<u16> = title.encode_utf16().chain(std::iter::once(0)).collect();
        let initial_units: Option<Vec<u16>> = initial_dir
            .filter(|dir| !dir.is_empty())
            .map(|dir| dir.encode_utf16().chain(std::iter::once(0)).collect());
        let mut buffer = vec![0u16; 32 * 1024];
        let mut dialog: OPENFILENAMEW = unsafe { std::mem::zeroed() };
        dialog.lStructSize = std::mem::size_of::<OPENFILENAMEW>() as u32;
        dialog.lpstrFilter = filter_units.as_ptr();
        dialog.lpstrFile = buffer.as_mut_ptr();
        dialog.nMaxFile = buffer.len() as u32;
        dialog.lpstrTitle = title_units.as_ptr();
        dialog.lpstrInitialDir = initial_units
            .as_ref()
            .map(|units| units.as_ptr())
            .unwrap_or(std::ptr::null());
        let mut flags = OFN_EXPLORER | OFN_FILEMUSTEXIST | OFN_PATHMUSTEXIST | OFN_HIDEREADONLY
            | OFN_NOCHANGEDIR;
        if multiple {
            flags |= OFN_ALLOWMULTISELECT;
        }
        dialog.Flags = flags;
        let opened = unsafe { GetOpenFileNameW(&mut dialog) };
        if opened == 0 {
            return None;
        }
        // OFN_EXPLORER 下多选返回「目录\0文件1\0文件2\0\0」，单选返回「完整路径\0\0」
        let mut parts: Vec<String> = Vec::new();
        let mut start = 0usize;
        while start < buffer.len() {
            let Some(len) = buffer[start..].iter().position(|unit| *unit == 0) else {
                break;
            };
            if len == 0 {
                break;
            }
            parts.push(String::from_utf16_lossy(&buffer[start..start + len]));
            start += len + 1;
        }
        if parts.is_empty() {
            return None;
        }
        if parts.len() == 1 {
            return Some(parts.remove(0));
        }
        let dir = std::path::PathBuf::from(parts.remove(0));
        let paths: Vec<String> = parts
            .into_iter()
            .map(|name| dir.join(name).display().to_string())
            .collect();
        Some(paths.join("\n"))
    }

    /// 通用「另存为」对话框（扩展 `runany.dialog.saveFile`）。
    pub fn save_file_dialog_ex(
        title: &str,
        default_name: Option<&str>,
        filter: Option<&str>,
        initial_dir: Option<&str>,
    ) -> Option<String> {
        let title = title.to_string();
        let default_name = default_name.map(|text| text.to_string());
        let filter = filter.map(|text| text.to_string());
        let initial = initial_dir.map(|text| text.to_string());
        in_dialog_thread(move || {
            save_file_dialog_inner(
                &title,
                default_name.as_deref(),
                filter.as_deref(),
                initial.as_deref(),
            )
        })
    }

    fn save_file_dialog_inner(
        title: &str,
        default_name: Option<&str>,
        filter: Option<&str>,
        initial_dir: Option<&str>,
    ) -> Option<String> {
        use windows_sys::Win32::UI::Controls::Dialogs::{
            GetSaveFileNameW, OFN_EXPLORER, OFN_HIDEREADONLY, OFN_NOCHANGEDIR,
            OFN_OVERWRITEPROMPT, OFN_PATHMUSTEXIST, OPENFILENAMEW,
        };
        let default_filter = "所有文件 (*.*)\0*.*\0\0";
        let filter_text = filter.filter(|text| !text.is_empty()).unwrap_or(default_filter);
        let mut filter_units: Vec<u16> = filter_text.encode_utf16().collect();
        if !filter_units.ends_with(&[0]) {
            filter_units.push(0);
        }
        if !filter_units.ends_with(&[0, 0]) {
            filter_units.push(0);
        }
        let title_units: Vec<u16> = title.encode_utf16().chain(std::iter::once(0)).collect();
        let initial_units: Option<Vec<u16>> = initial_dir
            .filter(|dir| !dir.is_empty())
            .map(|dir| dir.encode_utf16().chain(std::iter::once(0)).collect());
        let mut buffer = vec![0u16; 4096];
        if let Some(name) = default_name.filter(|name| !name.is_empty()) {
            for (slot, unit) in buffer.iter_mut().zip(name.encode_utf16()).skip(0) {
                *slot = unit;
            }
        }
        let mut dialog: OPENFILENAMEW = unsafe { std::mem::zeroed() };
        dialog.lStructSize = std::mem::size_of::<OPENFILENAMEW>() as u32;
        dialog.lpstrFilter = filter_units.as_ptr();
        dialog.lpstrFile = buffer.as_mut_ptr();
        dialog.nMaxFile = buffer.len() as u32;
        dialog.lpstrTitle = title_units.as_ptr();
        dialog.lpstrInitialDir = initial_units
            .as_ref()
            .map(|units| units.as_ptr())
            .unwrap_or(std::ptr::null());
        dialog.Flags = OFN_EXPLORER | OFN_PATHMUSTEXIST | OFN_HIDEREADONLY | OFN_NOCHANGEDIR
            | OFN_OVERWRITEPROMPT;
        let opened = unsafe { GetSaveFileNameW(&mut dialog) };
        if opened == 0 {
            return None;
        }
        let len = buffer.iter().position(|unit| *unit == 0).unwrap_or(0);
        (len > 0).then(|| String::from_utf16_lossy(&buffer[..len]))
    }

    /// 剪贴板里的 PNG 原始字节（浏览器 / 截图工具复制图片时通常会提供 `"PNG"` 格式）。
    pub fn read_clipboard_png() -> Option<Vec<u8>> {
        let format = super::registered_format("PNG");
        if format == 0 {
            return None;
        }
        unsafe {
            if !open_clipboard() {
                return None;
            }
            let bytes = format_bytes(format);
            CloseClipboard();
            bytes
        }
    }

    /// 剪贴板里的 DIB / DIBV5 原始字节（CF_DIB 优先，其次 CF_DIBV5；不带 14 字节 BMP 文件头）。
    pub fn read_clipboard_dib() -> Option<Vec<u8>> {
        unsafe {
            if !open_clipboard() {
                return None;
            }
            let bytes = format_bytes(super::CF_DIB).or_else(|| format_bytes(super::CF_DIBV5));
            CloseClipboard();
            bytes
        }
    }

    /// 把若干文件路径放进剪贴板（CF_HDROP，资源管理器能直接粘贴）。
    pub fn write_clipboard_files(paths: &[String]) -> Result<(), String> {
        let files: Vec<&String> = paths.iter().filter(|path| !path.trim().is_empty()).collect();
        if files.is_empty() {
            return Err("没有文件路径".into());
        }
        // DROPFILES { pFiles(DWORD)=20, pt.x(LONG), pt.y(LONG), fNC(BOOL), fWide(BOOL) } = 20 字节
        let mut bytes: Vec<u8> = Vec::new();
        bytes.extend_from_slice(&20u32.to_le_bytes());
        bytes.extend_from_slice(&0i32.to_le_bytes());
        bytes.extend_from_slice(&0i32.to_le_bytes());
        bytes.extend_from_slice(&0i32.to_le_bytes());
        bytes.extend_from_slice(&1i32.to_le_bytes()); // fWide = TRUE
        for path in &files {
            let normalized = path.replace('/', "\\");
            for unit in normalized.encode_utf16() {
                bytes.extend_from_slice(&unit.to_le_bytes());
            }
            bytes.extend_from_slice(&0u16.to_le_bytes());
        }
        bytes.extend_from_slice(&0u16.to_le_bytes()); // 结尾双 NUL
        unsafe {
            if !open_clipboard() {
                return Err("剪贴板被占用，请稍后再试".into());
            }
            EmptyClipboard();
            let memory = GlobalAlloc(GMEM_MOVEABLE, bytes.len());
            if memory.is_null() {
                CloseClipboard();
                return Err("内存分配失败".into());
            }
            let pointer = GlobalLock(memory) as *mut u8;
            if pointer.is_null() {
                CloseClipboard();
                return Err("内存锁定失败".into());
            }
            std::ptr::copy_nonoverlapping(bytes.as_ptr(), pointer, bytes.len());
            GlobalUnlock(memory);
            let ok = SetClipboardData(CF_HDROP, memory as HANDLE);
            if ok.is_null() {
                // 失败时内存还归我们
                windows_sys::Win32::Foundation::GlobalFree(memory as _);
                CloseClipboard();
                return Err("写入剪贴板失败".into());
            }
            CloseClipboard();
        }
        Ok(())
    }

    /// 把一张图写进剪贴板：CF_DIB（32 位 BGRA，自底向上）+ 可选 PNG 注册格式。
    pub fn write_clipboard_image(dib: &[u8], png: Option<&[u8]>) -> Result<(), String> {
        unsafe {
            if !open_clipboard() {
                return Err("剪贴板被占用，请稍后再试".into());
            }
            EmptyClipboard();
            let put = |format: u32, data: &[u8]| -> bool {
                let memory = GlobalAlloc(GMEM_MOVEABLE, data.len());
                if memory.is_null() {
                    return false;
                }
                let pointer = GlobalLock(memory) as *mut u8;
                if pointer.is_null() {
                    return false;
                }
                std::ptr::copy_nonoverlapping(data.as_ptr(), pointer, data.len());
                GlobalUnlock(memory);
                let ok = SetClipboardData(format, memory as HANDLE);
                if ok.is_null() {
                    windows_sys::Win32::Foundation::GlobalFree(memory as _);
                    return false;
                }
                true
            };
            let ok = put(super::CF_DIB, dib);
            if ok {
                if let Some(png) = png {
                    let format = super::registered_format("PNG");
                    if format != 0 {
                        let _ = put(format, png);
                    }
                }
            }
            CloseClipboard();
            if ok {
                Ok(())
            } else {
                Err("写入剪贴板失败".into())
            }
        }
    }

    /// 清空剪贴板（扩展 `runany.clipboard.clear`）。
    pub fn clear_clipboard() -> Result<(), String> {
        unsafe {
            if !open_clipboard() {
                return Err("剪贴板被占用，请稍后再试".into());
            }
            EmptyClipboard();
            CloseClipboard();
        }
        Ok(())
    }

    /// MCI 音频播放：`play <path> [from 0]`（mp3 / wav / m4a 等，走系统解码器，异步）。
    pub fn audio_play_file(path: &str) -> Result<(), String> {
        
        let _ = audio_stop();
        let path = path.replace('"', "");
        let cmd = format!("open \"{path}\" alias runany_ext_audio");
        unsafe {
            if mci_execute(&cmd) != 0 {
                return Err("无法打开音频文件（格式不支持或路径不存在）".into());
            }
            let status = mci_execute("play runany_ext_audio");
            if status != 0 {
                let _ = mci_execute("close runany_ext_audio");
                return Err("播放失败".into());
            }
        }
        Ok(())
    }

    /// 停止 MCI 音频并释放别名（`runany.audio.stop`）。
    pub fn audio_stop() -> Result<(), String> {
        unsafe {
            let _ = mci_execute("stop runany_ext_audio");
            let _ = mci_execute("close runany_ext_audio");
        }
        Ok(())
    }

    unsafe fn mci_execute(cmd: &str) -> u32 {
        use windows_sys::Win32::Media::Multimedia::mciSendStringW;
        let wide: Vec<u16> = cmd.encode_utf16().chain(std::iter::once(0)).collect();
        mciSendStringW(wide.as_ptr(), std::ptr::null_mut(), 0, std::ptr::null_mut())
    }

    /// 系统提示音（`runany.audio.beep`）：走 winmm 的 PlaySoundW 别名，异步不阻塞。
    pub fn message_beep(kind: &str) -> bool {
        use windows_sys::Win32::Media::Audio::{PlaySoundW, SND_ALIAS, SND_ASYNC, SND_NODEFAULT};
        let alias = match kind.trim().to_ascii_lowercase().as_str() {
            "error" | "fail" => "SystemHand",
            "warn" | "warning" => "SystemExclamation",
            "question" | "info" => "SystemQuestion",
            "ok" | "success" | "asterisk" => "SystemAsterisk",
            _ => "SystemDefault",
        };
        let wide: Vec<u16> = alias.encode_utf16().chain(std::iter::once(0)).collect();
        unsafe {
            PlaySoundW(
                wide.as_ptr(),
                std::ptr::null_mut(),
                SND_ALIAS | SND_ASYNC | SND_NODEFAULT,
            ) != 0
        }
    }
}

#[cfg(windows)]
pub use imp::{
    clipboard_has_files, clipboard_has_image, clipboard_image_size,
    clipboard_sequence, cursor_position, font_families, foreground_window, hide_window,
    icon_pixels, is_maximized, left_button_down, local_time, move_window, native_round_corners, pinyin_initial,
    pick_image_file, pick_program_file, pick_ini_file, pick_script_file, pick_zip_file, pick_any_file, app_path_from_registry, http_request, decode_ansi, raise_above, raise_window, read_clipboard_files, read_clipboard_text,
    bring_to_front, restore_clipboard, client_size,
    restore_window, screen_color_at_cursor, send_keys, send_text, set_foreground,
    set_rounded_corners, set_rounded_corners_with, refresh_round_region_with, disable_dwm_round_corners, clear_window_region, set_window_opacity, show_window, snapshot_clipboard, start_system_drag,
    wait_foreground, wait_modifiers_released, release_modifiers, win_key_down,
    watch_foreground, window_process_id,
    process_name_of_window, input_context, preview_context, context_of_window,
    foreground_process_name, window_at_cursor, selection_target, capture_target,
    caps_lock_on, window_rect_exact, client_origin, cursor_over_hwnd, move_cursor_to_window,
    send_right_click, capture_screen, clip_region_size, disable_window_shadow, window_title, clip_round_region, pick_folder_for, other_instance_count, scale_factor_at_cursor, signal_command_event, wait_command_event, hwnd_of, window_alive, post_close, move_resize_window, monitor_count, monitor_work_area, monitor_work_rects, monitor_rects, scale_factor_at_point, monitor_rect_at_cursor, monitor_work_rect_at_cursor, disable_resize, set_ime_position, file_version, kill_process, find_window,
    process_path_of_window,
    sibling_processes, open_file_location, open_folder, open_url, run_command, split_command_line, split_command_raw,
    process_alive, post_wm_command, ahk_window_scripts, ahk_windows, pick_folder,
    mouse_buttons_down, raise_ime_windows, arm_mouse_combo, consume_mouse_combo, mark_mouse_plain, shell_execute, reg_write_last_key, create_process, spawn_hidden,
    ime_composition_active, raise_window_soft, move_window_to, move_window_only, scale_factor_of_hwnd, last_foreign_foreground, release_foreground_for_capture, any_mouse_button_down, set_tool_window, enable_window, set_no_activate, set_edit_taskbar,
    system_uptime_ms, is_elevated, target_is_elevated, kill_other_instances, http_get, http_get_bytes, http_get_with_type,
    decode_codepage, window_scale,
    install_input_hooks, set_key_gate, set_mouse_gate, add_mouse_sink, numlock_on, press_numlock, set_window_icon, toggle_caps_lock_injected,
    modifier_state, click_tick, send_backspaces, send_virtual_key,
    ime_composing, caret_rect,
    window_is_self, cursor_over_self, input_target, caret_index,
    set_window_bounds, minimize_window, toggle_maximize, window_work_area,
    process_ids, top_windows, activate_or_minimize, close_window, launch_as, split_command,
    monitor_off, empty_recycle_bin, ahk_from_registry,
    make_click_through, set_click_through,
    resize_window, fit_client_size, fit_client_size_at, ime_composition_len, send_text_with_keys, paste_text,
    cursor_position_physical, screen_size_physical, set_topmost, set_window_border, cursor_in_window,
    running_process_names,
    parse_hex_color,
    work_area_insets, window_rect, write_clipboard_text, zed_window_handles,
    trim_working_set,
    cancel_ime_composition, cancel_ime_composition_in, place_ime_in,
    keys_held_count_ex, mouse_button_token, matching_process_names, window_facts, set_window_owner,
    pick_files_dialog_ex, save_file_dialog_ex, read_clipboard_png, read_clipboard_dib,
    write_clipboard_files, write_clipboard_image, clear_clipboard,
    audio_play_file, audio_stop, message_beep,
};

/// 写法 → 虚拟键码（`Num7` / `PgUp` / `F13` 这些都在里面）。
#[cfg(windows)]
pub(crate) use imp::virtual_key;
#[cfg(windows)]
pub use imp::keys_held_count;

#[cfg(not(windows))]
pub fn keys_held_count(_keys: &str) -> Option<usize> {
    None
}

#[cfg(not(windows))]
pub fn keys_held_count_ex(_keys: &str, _assume_mouse: Option<u8>) -> Option<usize> {
    None
}

#[cfg(not(windows))]
pub fn mouse_button_token(_name: &str) -> Option<u8> {
    None
}

#[cfg(not(windows))]
pub fn matching_process_names() -> Vec<String> {
    Vec::new()
}

#[cfg(not(windows))]
pub fn window_facts(_include_hidden: bool) -> Vec<(String, String, String)> {
    Vec::new()
}

#[cfg(not(windows))]
pub fn set_window_owner(_hwnd: isize, _owner: isize) {}

#[cfg(not(windows))]
pub(crate) fn virtual_key(_name: &str) -> Option<u16> {
    None
}

/// 非客户区命中代码（和 winuser.h 里的 HTxxx 一致）。
pub const HT_CAPTION: i32 = 2;

// ---- 热字符串那套（其它平台全是空实现）----

#[cfg(not(windows))]
pub fn install_input_hooks(
    _key: Box<dyn Fn(RawKey) -> bool + Send>,
    _pointer: Box<dyn Fn() + Send>,
) -> bool {
    false
}

#[cfg(not(windows))]
pub fn ensure_input_hooks() -> bool {
    false
}

#[cfg(not(windows))]
pub fn set_key_gate(_gate: Box<dyn Fn(RawKey) -> bool + Send + Sync>) -> bool {
    false
}

#[cfg(not(windows))]
pub fn set_mouse_gate(_gate: Box<dyn Fn(RawMouse) -> bool + Send + Sync>) -> bool {
    false
}

#[cfg(not(windows))]
pub fn add_mouse_sink(_sink: Box<dyn Fn(RawMouse) -> bool + Send + Sync>) -> bool {
    false
}

#[cfg(not(windows))]
pub fn add_key_sink(_sink: Box<dyn Fn(RawKey) -> bool + Send + Sync>) -> bool {
    false
}

#[cfg(not(windows))]
pub fn add_pointer_sink(_sink: Box<dyn Fn() + Send + Sync>) -> bool {
    false
}

#[cfg(not(windows))]
pub fn numlock_on() -> bool {
    false
}

#[cfg(not(windows))]
pub fn modifier_state() -> [bool; 8] {
    [false; 8]
}

#[cfg(not(windows))]
pub fn press_numlock() {}

#[cfg(not(windows))]
pub fn click_tick() -> u64 {
    0
}

#[cfg(not(windows))]
pub fn send_backspaces(_count: usize) {}

#[cfg(not(windows))]
pub fn send_virtual_key(_vk: u16) {}

#[cfg(not(windows))]
pub fn selection_target() -> isize {
    0
}

#[cfg(not(windows))]
pub fn ime_composing() -> bool {
    false
}

#[cfg(not(windows))]
pub fn pick_ini_file() -> Option<String> {
    None
}

#[cfg(not(windows))]
pub fn caret_index(_hwnd: isize) -> Option<usize> {
    None
}

#[cfg(not(windows))]
pub fn set_window_bounds(_hwnd: isize, _x: i32, _y: i32, _width: i32, _height: i32) {}

#[cfg(not(windows))]
pub fn minimize_window(_hwnd: isize) {}

#[cfg(not(windows))]
pub fn process_ids(_exe: &str) -> Vec<u32> {
    Vec::new()
}

#[cfg(not(windows))]
pub fn top_windows(_pids: &[u32]) -> Vec<isize> {
    Vec::new()
}

#[cfg(not(windows))]
pub fn activate_or_minimize(_hwnd: isize) {}

#[cfg(not(windows))]
pub fn close_window(_hwnd: isize) {}

#[cfg(not(windows))]
pub fn launch_as(
    _command: &str,
    _as_admin: bool,
    _dir: Option<&str>,
    _window: &str,
) -> Result<(), String> {
    Err("这个平台上还不支持".to_string())
}

#[cfg(not(windows))]
pub fn split_command(_command: &str) -> (String, String) {
    (String::new(), String::new())
}

#[cfg(not(windows))]
pub fn toggle_maximize(_hwnd: isize) -> Result<(), String> {
    Err("仅 Windows".into())
}

#[cfg(not(windows))]
pub fn toggle_topmost(_hwnd: isize) -> Result<(), String> {
    Err("仅 Windows".into())
}

#[cfg(not(windows))]
pub fn window_work_area(_hwnd: isize) -> Option<(i32, i32, i32, i32)> {
    None
}

#[cfg(not(windows))]
pub fn monitor_off() {}

#[cfg(not(windows))]
pub fn empty_recycle_bin() -> Result<(), String> {
    Err("仅 Windows".into())
}

#[cfg(not(windows))]
pub fn ahk_from_registry() -> Option<String> {
    None
}

#[cfg(not(windows))]
pub fn decode_ansi(_bytes: &[u8]) -> Option<String> {
    None
}

#[cfg(not(windows))]
pub fn window_is_self(_hwnd: isize) -> bool {
    false
}

#[cfg(not(windows))]
pub fn pinyin_initial(_ch: char) -> Option<char> {
    None
}

#[cfg(not(windows))]
pub fn cursor_over_self() -> bool {
    false
}

#[cfg(not(windows))]
pub fn input_target() -> (isize, isize) {
    (0, 0)
}

#[cfg(not(windows))]
pub fn caret_rect() -> Option<(i32, i32, i32, i32)> {
    None
}

#[cfg(not(windows))]
pub fn make_click_through(_hwnd: isize) {}

#[cfg(not(windows))]
pub fn set_click_through(_hwnd: isize, _on: bool) {}

#[cfg(not(windows))]
pub fn resize_window(_hwnd: isize, _width: f32, _height: f32, _scale: f32) {}

#[cfg(not(windows))]
pub fn window_rect(_hwnd: isize) -> Option<(i32, i32, i32, i32)> {
    None
}

#[cfg(not(windows))]
pub fn client_size(_hwnd: isize) -> Option<(i32, i32)> {
    None
}

#[cfg(not(windows))]
pub fn zed_window_handles() -> Vec<isize> {
    Vec::new()
}

#[cfg(not(windows))]
pub fn font_families() -> Vec<String> {
    Vec::new()
}

#[cfg(not(windows))]
pub fn raise_window(_hwnd: isize) {}

#[cfg(not(windows))]
pub fn raise_above(_hwnd: isize) {}

#[cfg(not(windows))]
pub fn bring_to_front(_hwnd: isize) {}

#[cfg(not(windows))]
pub fn pick_image_file() -> Option<String> {
    None
}

#[cfg(not(windows))]
pub fn pick_script_file() -> Option<String> {
    None
}

#[cfg(not(windows))]
pub fn pick_zip_file() -> Option<String> {
    None
}

#[cfg(not(windows))]
pub fn pick_any_file(_title: &str) -> Option<String> {
    None
}

#[cfg(not(windows))]
pub fn app_path_from_registry(_exe: &str) -> Option<String> {
    None
}

#[cfg(not(windows))]
pub fn http_request(
    _url: &str,
    _method: &str,
    _headers: &str,
    _body: Option<&[u8]>,
    _timeout_ms: u32,
    _max_bytes: usize,
) -> Result<(u16, Vec<u8>, String), String> {
    Err("这个平台上还不支持".into())
}

#[cfg(not(windows))]
pub fn pick_program_file() -> Option<String> {
    None
}

#[cfg(not(windows))]
pub fn set_rounded_corners(_hwnd: isize, _scale: f32) {}

#[cfg(not(windows))]
pub fn set_rounded_corners_with(_hwnd: isize, _scale: f32, _radius: f32) {}

#[cfg(not(windows))]
pub fn refresh_round_region_with(_hwnd: isize, _scale: f32, _radius: f32) {}

#[cfg(not(windows))]
pub fn start_system_drag(_hwnd: isize, _area: i32) {}

#[cfg(not(windows))]
pub fn restore_window(_hwnd: isize) {}

#[cfg(not(windows))]
pub fn native_round_corners(_hwnd: isize) {}

#[cfg(not(windows))]
pub fn is_maximized(_hwnd: isize) -> bool {
    false
}

#[cfg(not(windows))]
pub fn move_window(_hwnd: isize, _x: i32, _y: i32) {}

#[cfg(not(windows))]
pub fn send_keys(_input: &str) -> Result<(), String> {
    Err("这个平台上还不支持发送按键".to_string())
}

#[cfg(not(windows))]
pub fn send_text(_text: &str) -> Result<(), String> {
    Err("这个平台上还不支持发送文本".to_string())
}

#[cfg(not(windows))]
pub fn foreground_window() -> isize {
    0
}

#[cfg(not(windows))]
pub fn capture_target() -> isize {
    0
}

#[cfg(not(windows))]
pub fn watch_foreground() {}

#[cfg(not(windows))]
pub fn is_desktop_window(_hwnd: isize) -> bool {
    false
}

#[cfg(not(windows))]
pub fn window_title(_hwnd: isize) -> String {
    String::new()
}

#[cfg(not(windows))]
pub fn set_edit_taskbar(_hwnd: isize, _on: bool, _title: &str, _no_activate: bool) {}

#[cfg(not(windows))]
pub fn wait_foreground(_hwnd: isize, _max_ms: u64) -> bool {
    false
}

#[cfg(not(windows))]
pub fn left_button_down() -> bool {
    false
}

#[cfg(not(windows))]
pub fn screen_color_at_cursor() -> Option<u32> {
    None
}

#[cfg(not(windows))]
pub fn set_foreground(_hwnd: isize) {}

#[cfg(not(windows))]
pub fn hide_window(_hwnd: isize) {}

#[cfg(not(windows))]
pub fn trim_working_set() {}

#[cfg(not(windows))]
pub fn set_window_opacity(_hwnd: isize, _opacity: f32) {}

#[cfg(not(windows))]
pub fn icon_pixels(_path: &str, _size: u32) -> Option<(u32, u32, Vec<u8>)> {
    None
}

#[cfg(not(windows))]
pub fn show_window(_hwnd: isize) {}

#[cfg(not(windows))]
pub fn work_area_insets() -> Option<(f32, f32, f32, f32)> {
    None
}

#[cfg(not(windows))]
pub fn clipboard_sequence() -> u32 {
    0
}

#[cfg(not(windows))]
pub fn cursor_position() -> (i32, i32) {
    (0, 0)
}

#[cfg(not(windows))]
pub fn snapshot_clipboard() -> Option<ClipboardBackup> {
    None
}

#[cfg(not(windows))]
pub fn restore_clipboard(_backup: &ClipboardBackup) {}

#[cfg(not(windows))]
pub fn read_clipboard_text() -> Option<String> {
    None
}

#[cfg(not(windows))]
pub fn clipboard_has_files() -> bool {
    false
}

#[cfg(not(windows))]
pub fn clipboard_has_image() -> bool {
    false
}

#[cfg(not(windows))]
pub fn read_clipboard_files() -> Vec<String> {
    Vec::new()
}

#[cfg(not(windows))]
pub fn clipboard_image_size() -> Option<(u32, u32)> {
    None
}

#[cfg(not(windows))]
pub fn write_clipboard_text(_text: &str) {}

#[cfg(not(windows))]
pub fn wait_modifiers_released(_max_ms: u64) -> bool {
    true
}

#[cfg(not(windows))]
pub fn release_modifiers() {}

#[cfg(not(windows))]
pub fn win_key_down() -> bool {
    false
}

#[cfg(not(windows))]
pub fn window_process_id(_hwnd: isize) -> u32 {
    0
}

#[cfg(not(windows))]
pub fn process_name_of_window(_hwnd: isize) -> Option<String> {
    None
}

#[cfg(not(windows))]
pub fn process_path_of_window(_hwnd: isize) -> Option<String> {
    None
}

#[cfg(not(windows))]
pub fn window_class(_hwnd: isize) -> String {
    String::new()
}

/// 非 Windows 上没有「前台窗口」这回事，条件一律读不到（写空条件仍然等于「到处生效」）。
#[cfg(not(windows))]
pub fn input_context(_mouse: bool) -> crate::when::Context {
    crate::when::Context::default()
}

#[cfg(not(windows))]
pub fn preview_context() -> crate::when::Context {
    crate::when::Context::default()
}

#[cfg(not(windows))]
pub fn context_of_window(_hwnd: isize) -> crate::when::Context {
    crate::when::Context::default()
}

#[cfg(not(windows))]
pub fn foreground_process_name() -> Option<String> {
    None
}

#[cfg(not(windows))]
pub fn window_at_cursor() -> isize {
    0
}

#[cfg(not(windows))]
pub fn cursor_position() -> (i32, i32) {
    (0, 0)
}



#[cfg(not(windows))]
pub fn system_uptime_ms() -> u64 {
    0
}

#[cfg(not(windows))]
pub fn kill_other_instances() -> usize {
    0
}

#[cfg(not(windows))]
pub fn http_get(_url: &str, _timeout_ms: u32) -> Result<(u16, String), String> {
    Err("只有 Windows 支持".to_string())
}

#[cfg(not(windows))]
pub fn http_get_bytes(
    _url: &str,
    _timeout_ms: u32,
    _max_bytes: usize,
) -> Result<(u16, Vec<u8>), String> {
    Err("只有 Windows 支持".to_string())
}

#[cfg(not(windows))]
pub fn http_get_with_type(
    _url: &str,
    _timeout_ms: u32,
    _max_bytes: usize,
) -> Result<(u16, Vec<u8>, String), String> {
    Err("只有 Windows 支持".to_string())
}

#[cfg(not(windows))]
pub fn decode_codepage(_bytes: &[u8], _codepage: u32) -> Option<String> {
    None
}

#[cfg(not(windows))]
pub fn window_scale(_hwnd: isize) -> Option<f32> {
    None
}

#[cfg(not(windows))]
pub fn fit_client_size(_hwnd: isize, _width: f32, _height: f32, _scale: f32) {}

#[cfg(not(windows))]
pub fn ime_composition_len(_hwnd: isize) -> usize {
    0
}

#[cfg(not(windows))]
pub fn send_text_with_keys(text: &str) -> Result<(), String> {
    Err(format!("只有 Windows 支持：{text}"))
}

#[cfg(not(windows))]
pub fn paste_text(_text: &str, _wait_ms: u64) -> Result<(), String> {
    Err("只有 Windows 支持".to_string())
}

#[cfg(not(windows))]
pub fn cursor_position_physical() -> Option<(i32, i32)> {
    None
}

#[cfg(not(windows))]
pub fn screen_size_physical() -> (i32, i32) {
    (1920, 1080)
}

#[cfg(not(windows))]
pub fn target_is_elevated() -> bool {
    false
}

#[cfg(not(windows))]
pub fn is_elevated() -> bool {
    false
}


/// 非 Windows 平台用 SystemTime 折算一个「够用」的 UTC 时间。
#[cfg(not(windows))]
pub fn local_time() -> LocalTime {
    use std::time::{SystemTime, UNIX_EPOCH};
    let seconds = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_secs())
        .unwrap_or(0);
    let days = seconds / 86_400;
    let rest = seconds % 86_400;
    // 1970-01-01 起按 400 年一个周期折算民用日期
    let (year, month, day) = civil_from_days(days as i64);
    LocalTime {
        year: year as u16,
        month: month as u16,
        day: day as u16,
        hour: (rest / 3600) as u16,
        minute: ((rest % 3600) / 60) as u16,
        second: (rest % 60) as u16,
    }
}

/// 天数（1970-01-01 起）→ (年, 月, 日)。Howard Hinnant 的 `civil_from_days`。
#[cfg(not(windows))]
fn civil_from_days(days: i64) -> (i32, u32, u32) {
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    ((y + if m <= 2 { 1 } else { 0 }) as i32, m, d)
}

#[cfg(all(test, windows))]
mod tests {
    use super::imp::{resolve_on_path, virtual_key};

    /// 裸名字（`cmd.exe`）要在 PATH 里解析成完整路径 ——
    /// 这是「运行方式 = AHK Run」能跑起来的前提
    #[test]
    fn bare_program_names_resolve_on_path() {
        let found = resolve_on_path("cmd.exe").expect("系统里总有 cmd.exe");
        assert!(found.to_ascii_lowercase().ends_with("cmd.exe"), "{found}");
        assert!(resolve_on_path("绝对不存在的程序名.exe").is_none());
    }

    #[test]
    fn key_names_map_to_virtual_keys() {
        assert_eq!(virtual_key("a"), Some(0x41));
        assert_eq!(virtual_key("5"), Some(0x35));
        assert_eq!(virtual_key("F12"), Some(0x7B));
        assert_eq!(virtual_key("enter"), Some(0x0D));
        assert_eq!(virtual_key("esc"), Some(0x1B));
        assert_eq!(virtual_key("-"), Some(0xBD));
        assert_eq!(virtual_key("Ctrl"), None);
    }

    /// 造一份 `CF_HDROP`：20 字节头 + 双 NUL 结尾的路径串。
    fn dropfiles(paths: &[&str], wide: bool) -> Vec<u8> {
        let mut bytes = Vec::new();
        bytes.extend_from_slice(&20u32.to_le_bytes()); // pFiles
        bytes.extend_from_slice(&0i32.to_le_bytes()); // pt.x
        bytes.extend_from_slice(&0i32.to_le_bytes()); // pt.y
        bytes.extend_from_slice(&0i32.to_le_bytes()); // fNC
        bytes.extend_from_slice(&(wide as i32).to_le_bytes()); // fWide
        for path in paths {
            if wide {
                for unit in path.encode_utf16() {
                    bytes.extend_from_slice(&unit.to_le_bytes());
                }
                bytes.extend_from_slice(&0u16.to_le_bytes());
            } else {
                bytes.extend_from_slice(path.as_bytes());
                bytes.push(0);
            }
        }
        if wide {
            bytes.extend_from_slice(&0u16.to_le_bytes());
        } else {
            bytes.push(0);
        }
        bytes
    }

    #[test]
    fn dropfiles_are_parsed_in_both_encodings() {
        assert_eq!(
            super::parse_dropfiles(&dropfiles(&["C:\\a\\一.txt", "D:\\二.png"], true)),
            vec!["C:\\a\\一.txt".to_string(), "D:\\二.png".to_string()]
        );
        assert_eq!(
            super::parse_dropfiles(&dropfiles(&["C:\\plain.txt"], false)),
            vec!["C:\\plain.txt".to_string()]
        );
        // 结构不对的时候宁可返回空，也不要乱读
        assert!(super::parse_dropfiles(&[0, 1, 2]).is_empty());
        assert!(super::parse_dropfiles(&[0u8; 24]).is_empty());
    }

    #[test]
    fn dib_size_handles_negative_height() {
        let mut bytes = Vec::new();
        bytes.extend_from_slice(&40u32.to_le_bytes()); // biSize
        bytes.extend_from_slice(&1024i32.to_le_bytes()); // biWidth
        bytes.extend_from_slice(&(-768i32).to_le_bytes()); // 自上而下
        assert_eq!(super::parse_dib_size(&bytes), Some((1024, 768)));

        // BITMAPCOREHEADER：宽高是 u16（整块头 12 字节）
        let mut core = Vec::new();
        core.extend_from_slice(&12u32.to_le_bytes());
        core.extend_from_slice(&320u16.to_le_bytes());
        core.extend_from_slice(&240u16.to_le_bytes());
        core.extend_from_slice(&1u16.to_le_bytes()); // bcPlanes
        core.extend_from_slice(&24u16.to_le_bytes()); // bcBitCount
        assert_eq!(super::parse_dib_size(&core), Some((320, 240)));
        assert_eq!(super::parse_dib_size(&[0, 1]), None);
    }

    #[test]
    fn png_size_comes_from_the_ihdr_chunk() {
        let mut bytes = vec![0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a];
        bytes.extend_from_slice(&13u32.to_be_bytes());
        bytes.extend_from_slice(b"IHDR");
        bytes.extend_from_slice(&1920u32.to_be_bytes());
        bytes.extend_from_slice(&1080u32.to_be_bytes());
        assert_eq!(super::parse_png_size(&bytes), Some((1920, 1080)));
        assert_eq!(super::parse_png_size(b"not a png at all, really"), None);
    }

    #[test]
    #[ignore = "需要手动往剪贴板里放东西"]
    fn probe_clipboard() {
        println!("formats: {:?}", super::imp::clipboard_formats());
        println!("has_files: {}", super::clipboard_has_files());
        println!("files: {:?}", super::read_clipboard_files());
        println!("has_image: {}", super::clipboard_has_image());
        println!("image: {:?}", super::clipboard_image_size());
        println!("text: {:?}", super::read_clipboard_text());
    }

    #[test]
    fn clipboard_text_bytes_decode() {
        let wide: Vec<u8> = "你好"
            .encode_utf16()
            .flat_map(|unit| unit.to_le_bytes())
            .collect();
        assert_eq!(super::parse_wide_text(&wide), "你好");
        assert_eq!(super::parse_ansi_text(b"hello\0rest"), "hello");
        assert_eq!(super::parse_wide_text(b""), "");
    }
}

#[cfg(test)]
mod command_line_tests {
    use super::{run_command, split_command_line};

    /// 带引号的程序路径（用户实际写的那条 dopusrt 命令）。
    #[test]
    fn quoted_program_and_spaced_argument() {
        let line = r#""D:\软件\安装版\Directory Opus\dopusrt.exe" /acmd go OPENCONTAINER NEWTAB=findexisting path="C:\a b\c""#;
        let (program, args) = split_command_line(line).expect("应该能拆");
        assert_eq!(program, r"D:\软件\安装版\Directory Opus\dopusrt.exe");
        assert_eq!(
            args,
            vec![
                "/acmd".to_string(),
                "go".to_string(),
                "OPENCONTAINER".to_string(),
                "NEWTAB=findexisting".to_string(),
                r"path=C:\a b\c".to_string(),
            ]
        );
    }

    /// 不带引号但路径里有空格：按可执行后缀切。
    #[test]
    fn unquoted_program_with_spaces() {
        let (program, args) = split_command_line(r"C:\Program Files\Notepad++\notepad++.exe -n5").expect("拆");
        assert_eq!(program, r"C:\Program Files\Notepad++\notepad++.exe");
        assert_eq!(args, vec!["-n5".to_string()]);
    }


    /// `run_command` 现在把参数**原样**交给系统：程序和参数必须分得干净。
    #[test]
    fn split_command_raw_keeps_arguments_verbatim() {
        let line = r#""D:\软件\安装版\Directory Opus\dopusrt.exe" /acmd go OPENCONTAINER NEWTAB=findexisting path="D:\软件\绿色版2\FPilot\FP ilot.exe""#;
        let (program, rest) = super::split_command_raw(line).expect("拆");
        assert_eq!(program, r"D:\软件\安装版\Directory Opus\dopusrt.exe");
        assert_eq!(rest, r#" /acmd go OPENCONTAINER NEWTAB=findexisting path="D:\软件\绿色版2\FPilot\FP ilot.exe""#);
        // 参数里那对引号必须还在（Opus 靠它认出 path= 后面的整段）
        assert!(rest.contains("path=\""));
    }

    /// 真的能起一个进程（whoami 只打印用户名，不碰用户任何程序）。
    #[test]
    fn spawns_a_process() {
        assert!(run_command("whoami.exe").is_ok());
    }
}

