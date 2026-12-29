//! Windows 切换器浮层（应用图标、标题列表与缩略图三种样式）：面板大小的分层弹出窗口，内容用 Direct2D 画到 32 位 DIB，
//! 再 `UpdateLayeredWindow`。窗口不激活、不进任务栏，前台窗口不变。
//!
//! 尺寸与 macOS 浮层相同，乘以 `model.scale` 换算为物理像素。隐藏时释放 DIB、内存 DC 与绘制目标，
//! Direct2D 与 DirectWrite 工厂保留。面板内的鼠标事件由窗口消息接收，面板外的点击由钩子线程的 `WH_MOUSE_LL` 接收。

use std::cell::RefCell;
use std::collections::HashSet;
use std::sync::Arc;
use std::time::Instant;

use tabtile_core::switcher::{
    BADGE_H, BADGE_RADIUS, CARD_HEAD, CARD_HEAD_GAP, CARD_PAD, FOOTER_GAP, GAP, GROUP_CHIP_H,
    GROUP_INDENT, ICON_BADGE_INSET, ICON_BADGE_MAX_W, ICON_INSET, LINE_H, LIST_ICON, NAME_H,
    NAME_MIN_W, OverlayTheme, PADDING, PanelLayout, RING_INSET, RING_RADIUS, RING_WIDTH, ROW_H,
    Rgba, Style, TABS_HEAD_H, TILE, TITLE_H, TabLine, icons_height, icons_row_y, icons_view,
    middle_ellipsis, overlay_theme, pill_width,
};
use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, POINT, RECT, SIZE, WPARAM};
use windows::Win32::Graphics::Direct2D::Common::{
    D2D_RECT_F, D2D_SIZE_U, D2D1_ALPHA_MODE_PREMULTIPLIED, D2D1_COLOR_F, D2D1_FIGURE_BEGIN_HOLLOW,
    D2D1_FIGURE_END_OPEN, D2D1_GRADIENT_STOP, D2D1_PIXEL_FORMAT,
};
use windows::Win32::Graphics::Direct2D::{
    D2D1_BITMAP_INTERPOLATION_MODE_LINEAR, D2D1_BITMAP_PROPERTIES, D2D1_CAP_STYLE_ROUND,
    D2D1_DRAW_TEXT_OPTIONS_CLIP, D2D1_DRAW_TEXT_OPTIONS_ENABLE_COLOR_FONT, D2D1_EXTEND_MODE_CLAMP,
    D2D1_FACTORY_TYPE_SINGLE_THREADED, D2D1_FEATURE_LEVEL_DEFAULT, D2D1_GAMMA_2_2,
    D2D1_LINE_JOIN_ROUND, D2D1_LINEAR_GRADIENT_BRUSH_PROPERTIES, D2D1_RENDER_TARGET_PROPERTIES,
    D2D1_RENDER_TARGET_TYPE_DEFAULT, D2D1_RENDER_TARGET_USAGE_NONE, D2D1_ROUNDED_RECT,
    D2D1_STROKE_STYLE_PROPERTIES, D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE, D2D1CreateFactory,
    ID2D1Bitmap, ID2D1DCRenderTarget, ID2D1Factory, ID2D1SolidColorBrush,
};
use windows::Win32::Graphics::DirectWrite::{
    DWRITE_FACTORY_TYPE_SHARED, DWRITE_FONT_STRETCH_NORMAL, DWRITE_FONT_STYLE_NORMAL,
    DWRITE_FONT_WEIGHT, DWRITE_FONT_WEIGHT_MEDIUM, DWRITE_FONT_WEIGHT_NORMAL,
    DWRITE_FONT_WEIGHT_SEMI_BOLD, DWRITE_MEASURING_MODE_NATURAL, DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
    DWRITE_TEXT_ALIGNMENT_CENTER, DWRITE_TEXT_ALIGNMENT_LEADING, DWRITE_TEXT_METRICS,
    DWRITE_TRIMMING, DWRITE_TRIMMING_GRANULARITY_CHARACTER, DWRITE_WORD_WRAPPING_NO_WRAP,
    DWriteCreateFactory, IDWriteFactory, IDWriteTextFormat,
};
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;
use windows::Win32::Graphics::Gdi::{
    AC_SRC_ALPHA, AC_SRC_OVER, BI_RGB, BITMAPINFO, BITMAPINFOHEADER, BLENDFUNCTION,
    COLOR_HIGHLIGHT, COLOR_WINDOW, COLOR_WINDOWTEXT, CreateCompatibleDC, CreateDIBSection,
    DIB_RGB_COLORS, DeleteDC, DeleteObject, GetDC, GetSysColor, HBITMAP, HDC, HGDIOBJ, ReleaseDC,
    SelectObject,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Registry::{HKEY_CURRENT_USER, RRF_RT_REG_DWORD, RegGetValueW};
use windows::Win32::UI::Accessibility::{HCF_HIGHCONTRASTON, HIGHCONTRASTW};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, GetCursorPos, HWND_TOPMOST, MA_NOACTIVATE,
    PostMessageW, RegisterClassW, SPI_GETHIGHCONTRAST, SW_HIDE, SWP_NOACTIVATE, SWP_NOMOVE,
    SWP_NOSIZE, SWP_SHOWWINDOW, SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS, SetWindowPos, ShowWindow,
    SystemParametersInfoW, ULW_ALPHA, UpdateLayeredWindow, WM_LBUTTONDOWN, WM_MOUSEACTIVATE,
    WM_MOUSEMOVE, WNDCLASSW, WS_EX_LAYERED, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TOPMOST,
    WS_POPUP,
};
use windows::core::w;
use windows_numerics::Vector2;

use super::thumbs::{Dwm, DwmThumbs};
use super::{event_loop, hookrt};
use crate::{Bitmap, Event, OverlayModel, OverlayMouse, PreviewKind, Rect};

/// 面板最小宽度：放得下单段按键提示一行（标签列表多窗口时的两段提示在窄面板上截短末尾）。
const MIN_WIDTH: f32 = 380.0;
/// 底部按键提示前的上下箭头（逻辑单位）：各宽、高、线宽，两箭头间距，与文字的间距。
const ARROW_W: f32 = 7.0;
const ARROW_H: f32 = 10.0;
const ARROW_LINE: f32 = 1.5;
const ARROW_GAP: f32 = 2.0;
const ARROW_TEXT_GAP: f32 = 4.0;
/// 多窗口标签列表的按键提示里，“选择”与后面左右箭头之间的间距（逻辑单位）。
const HINT_SEGMENT_GAP: f32 = 8.0;

/// 面板大小的绘制表面：隐藏时整体释放（屏幕编号角标也用它）。
pub(super) struct Surface {
    pub(super) dc: HDC,
    dib: HBITMAP,
    old: HGDIOBJ,
    pub(super) target: ID2D1DCRenderTarget,
    size: (i32, i32),
}

impl Drop for Surface {
    fn drop(&mut self) {
        // SAFETY: 还原内存 DC 原来的位图后删除 DIB 与 DC；绘制目标随结构体释放。
        unsafe {
            SelectObject(self.dc, self.old);
            let _ = DeleteObject(self.dib.into());
            let _ = DeleteDC(self.dc);
        }
    }
}

struct Overlay {
    hwnd: HWND,
    d2d: ID2D1Factory,
    dwrite: IDWriteFactory,
    surface: Option<Surface>,
    /// 面板在屏幕上的位置与大小（物理像素）；隐藏时为 None。
    frame: Option<Rect>,
    /// 各项相对面板左上角的位置（物理像素）；不在可视区的为 None。
    tiles: Vec<Option<Rect>>,
    hover: Option<usize>,
    moved: bool,
    /// 本次显示时的光标屏幕位置：浮层出现在静止光标下时系统也会补发鼠标移动消息，位置没变的不算移动。
    cursor_at_show: Option<(i32, i32)>,
    /// 标签列表最近一次重排时的光标屏幕位置：重排会让静止光标下换成别的行，光标移开之前的移动消息不发悬停。
    still_at: Option<(i32, i32)>,
    /// 缩略图样式下注册在本窗口上的 DWM 缩略图。
    thumbs: DwmThumbs<Dwm>,
    /// 缩略图样式各项预览框相对面板左上角的位置（物理像素，不可见为 None）。
    preview_frames: Vec<Option<Rect>>,
    /// 各项当前显示的预览类型（诊断）；应用图标样式为空。
    kinds: Vec<Option<PreviewKind>>,
}

/// 一个缩略图会话的报告状态：会话号、下一批的序号、首帧时刻与上一帧的可见源窗口。
struct PreviewSession {
    id: u64,
    next_batch: u32,
    first: Option<Instant>,
    visible: HashSet<isize>,
}

thread_local! {
    static OVERLAY: RefCell<Option<Overlay>> = const { RefCell::new(None) };
    static PREVIEWS: RefCell<Option<PreviewSession>> = const { RefCell::new(None) };
    /// 最近一帧各项画出的角标底板相对面板左上角的位置（物理像素），先状态后窗口数（诊断）。
    /// 绘制函数拿不到 `Overlay`，在画每个底板时记到这里。
    static BADGES: RefCell<Vec<Vec<Rect>>> = const { RefCell::new(Vec::new()) };
    /// 最近一帧画出的部件名（诊断），见 `overlay_parts`；绘制函数在画对应部件时记到这里。
    static PARTS: RefCell<Vec<String>> = const { RefCell::new(Vec::new()) };
}

/// 记下第 `i` 项画出的一个角标底板（诊断用）：`status` 为真时排到该项最前，保持“先状态后窗口数”。
fn note_badge(i: usize, r: &D2D_RECT_F, status: bool) {
    let rect = Rect {
        x: r.left.round() as i32,
        y: r.top.round() as i32,
        w: (r.right - r.left).round() as i32,
        h: (r.bottom - r.top).round() as i32,
    };
    BADGES.with_borrow_mut(|all| {
        if all.len() <= i {
            all.resize(i + 1, Vec::new());
        }
        if status {
            all[i].insert(0, rect);
        } else {
            all[i].push(rect);
        }
    });
}

/// 开始缩略图会话 `session`：记下会话号，之后每批新进入可视区的项写一行 previews 报告。必须在主线程调用。
pub(crate) fn begin_previews(session: u64) {
    PREVIEWS.set(Some(PreviewSession {
        id: session,
        next_batch: 0,
        first: None,
        visible: HashSet::new(),
    }));
}

/// 结束缩略图会话 `session`。必须在主线程调用。
pub(crate) fn end_previews(session: u64) {
    PREVIEWS.with_borrow_mut(|p| {
        if p.as_ref().is_some_and(|p| p.id == session) {
            *p = None;
        }
    });
}

/// 同步后为新进入可视区的源窗口写一行报告：`targets` 为其数目，`ready` 为其中注册并更新成功的，其余为 `fallback`；
/// 时间相对本会话首帧（同步调用，`first_ms` 与 `all_ms` 相同）。没有新目标时不写。
fn report_batch(want: &[(usize, HWND, RECT)], ok: &[bool]) {
    PREVIEWS.with_borrow_mut(|p| {
        let Some(p) = p.as_mut() else { return };
        let now = Instant::now();
        let first = *p.first.get_or_insert(now);
        let fresh: Vec<(u64, bool)> = want
            .iter()
            .filter(|(_, h, _)| !p.visible.contains(&(h.0 as isize)))
            .map(|(i, h, _)| (h.0 as usize as u64, ok[*i]))
            .collect();
        p.visible = want.iter().map(|(_, h, _)| h.0 as isize).collect();
        if fresh.is_empty() {
            return;
        }
        let ids = |ready: bool| {
            fresh
                .iter()
                .filter(|(_, r)| *r == ready)
                .map(|(k, _)| k.to_string())
                .collect::<Vec<_>>()
                .join(",")
        };
        let ready = fresh.iter().filter(|(_, r)| *r).count();
        let ms = now.duration_since(first).as_millis();
        log::info!(
            "switcher: previews pid={} session={} batch={} targets={} ready={ready} fallback={} ready_ids={} fallback_ids={} first_ms={ms} all_ms={ms}",
            std::process::id(),
            p.id,
            p.next_batch,
            fresh.len(),
            fresh.len() - ready,
            ids(true),
            ids(false)
        );
        p.next_batch += 1;
    });
}

/// 系统应用是否为深色模式（注册表 `AppsUseLightTheme` 为 0）；读不到时按浅色。
fn dark() -> bool {
    let mut value = 1u32;
    let mut size = size_of::<u32>() as u32;
    // SAFETY: 输出缓冲区为 u32，大小如实传入。
    let err = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            w!("Software\\Microsoft\\Windows\\CurrentVersion\\Themes\\Personalize"),
            w!("AppsUseLightTheme"),
            RRF_RT_REG_DWORD,
            None,
            Some((&raw mut value).cast()),
            Some(&mut size),
        )
    };
    err.is_ok() && value == 0
}

/// 建浮层窗口与工厂（主线程首次显示时）。
fn create() -> Option<Overlay> {
    // SAFETY: 注册窗口类并创建本线程的分层弹出窗口；工厂为进程内对象。
    unsafe {
        let module = GetModuleHandleW(None).ok()?;
        let class = w!("TabTileOverlay");
        let wc = WNDCLASSW {
            lpfnWndProc: Some(overlay_proc),
            hInstance: module.into(),
            lpszClassName: class,
            ..Default::default()
        };
        RegisterClassW(&wc);
        let hwnd = CreateWindowExW(
            WS_EX_LAYERED | WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
            class,
            w!("TabTile"),
            WS_POPUP,
            0,
            0,
            0,
            0,
            None,
            None,
            Some(module.into()),
            None,
        )
        .ok()?;
        let factories = D2D1CreateFactory::<ID2D1Factory>(D2D1_FACTORY_TYPE_SINGLE_THREADED, None)
            .and_then(|d2d| {
                Ok((
                    d2d,
                    DWriteCreateFactory::<IDWriteFactory>(DWRITE_FACTORY_TYPE_SHARED)?,
                ))
            });
        let (d2d, dwrite) = match factories {
            Ok(f) => f,
            Err(e) => {
                log::error!("overlay: 创建 Direct2D/DirectWrite 工厂失败：{e}");
                let _ = DestroyWindow(hwnd);
                return None;
            }
        };
        Some(Overlay {
            hwnd,
            d2d,
            dwrite,
            surface: None,
            frame: None,
            tiles: Vec::new(),
            hover: None,
            moved: false,
            cursor_at_show: None,
            still_at: None,
            thumbs: DwmThumbs::new(Dwm),
            preview_frames: Vec::new(),
            kinds: Vec::new(),
        })
    }
}

/// 建面板大小的 DIB、内存 DC 与绑定它的 Direct2D 绘制目标。
pub(super) fn create_surface(d2d: &ID2D1Factory, size: (i32, i32)) -> Option<Surface> {
    let props = D2D1_RENDER_TARGET_PROPERTIES {
        r#type: D2D1_RENDER_TARGET_TYPE_DEFAULT,
        pixelFormat: D2D1_PIXEL_FORMAT {
            format: DXGI_FORMAT_B8G8R8A8_UNORM,
            alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
        },
        // 96 DPI：一个 DIP 即一个物理像素，尺寸由调用方乘以 scale。
        dpiX: 96.0,
        dpiY: 96.0,
        usage: D2D1_RENDER_TARGET_USAGE_NONE,
        minLevel: D2D1_FEATURE_LEVEL_DEFAULT,
    };
    let info = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: size.0,
            biHeight: -size.1,
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            ..Default::default()
        },
        ..Default::default()
    };
    // SAFETY: 先建绘制目标，再建内存 DC 与自顶向下的 32 位 DIB 并选入；失败时释放已建的对象（Surface 的 Drop）。
    unsafe {
        let target = d2d
            .CreateDCRenderTarget(&props)
            .inspect_err(|e| log::error!("overlay: 创建绘制目标失败：{e}"))
            .ok()?;
        let dc = CreateCompatibleDC(None);
        let mut bits = std::ptr::null_mut();
        let Ok(dib) = CreateDIBSection(Some(dc), &info, DIB_RGB_COLORS, &mut bits, None, 0) else {
            let _ = DeleteDC(dc);
            return None;
        };
        let old = SelectObject(dc, dib.into());
        let surface = Surface {
            dc,
            dib,
            old,
            target,
            size,
        };
        let rect = RECT {
            left: 0,
            top: 0,
            right: size.0,
            bottom: size.1,
        };
        surface.target.BindDC(surface.dc, &rect).ok()?;
        surface
            .target
            .SetTextAntialiasMode(D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE);
        Some(surface)
    }
}

/// 颜色（直通 alpha，Direct2D 画到预乘目标时自行换算）。
pub(super) fn color(r: f32, g: f32, b: f32, a: f32) -> D2D1_COLOR_F {
    D2D1_COLOR_F { r, g, b, a }
}

/// 配色转 Direct2D 颜色。
fn d2d(c: Rgba) -> D2D1_COLOR_F {
    color(c.r as f32, c.g as f32, c.b as f32, c.a as f32)
}

/// 当前要用的浮层配色：开了高对比度时取系统的窗口、文字、高亮色，否则按深浅色取共用配色。
fn theme() -> OverlayTheme {
    let mut hc = HIGHCONTRASTW {
        cbSize: size_of::<HIGHCONTRASTW>() as u32,
        ..Default::default()
    };
    // SAFETY: 输出缓冲区为 HIGHCONTRASTW，大小写在 cbSize 与 uiParam 中。
    let on = unsafe {
        SystemParametersInfoW(
            SPI_GETHIGHCONTRAST,
            hc.cbSize,
            Some((&mut hc as *mut HIGHCONTRASTW).cast()),
            SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
        )
    }
    .is_ok()
        && (hc.dwFlags.0 & HCF_HIGHCONTRASTON.0) != 0;
    if !on {
        return overlay_theme(dark());
    }
    // SAFETY: 读取系统颜色，索引为系统常量。
    unsafe {
        theme_from_sys(
            GetSysColor(COLOR_WINDOW),
            GetSysColor(COLOR_WINDOWTEXT),
            GetSysColor(COLOR_HIGHLIGHT),
            overlay_theme(dark()).badge,
        )
    }
}

/// 高对比度配色：前三个参数为 `GetSysColor` 的 COLORREF（`0x00BBGGRR`）。面板为纯窗口色、无渐变，
/// 文字与外轮廓为窗口文字色，选中环为高亮色且不填充；角标底板沿用普通外观的 `badge`（其上为白字）。
fn theme_from_sys(window: u32, text: u32, highlight: u32, badge: Rgba) -> OverlayTheme {
    let c = |v: u32| Rgba {
        r: f64::from(v & 0xFF) / 255.0,
        g: f64::from((v >> 8) & 0xFF) / 255.0,
        b: f64::from((v >> 16) & 0xFF) / 255.0,
        a: 1.0,
    };
    let (w, t, h) = (c(window), c(text), c(highlight));
    OverlayTheme {
        panel_top: w,
        panel_bottom: w,
        outline: t,
        ring: h,
        ring_fill: Rgba { a: 0.0, ..h },
        fg: t,
        fg2: t,
        badge,
    }
}

/// 矩形（物理像素）。
pub(super) fn rect_f(x: f32, y: f32, w: f32, h: f32) -> D2D_RECT_F {
    D2D_RECT_F {
        left: x,
        top: y,
        right: x + w,
        bottom: y + h,
    }
}

/// 字号为 `size`（物理像素）的单行文字格式；`center` 为水平垂直居中，否则左对齐。超出宽度时以省略号截断。
pub(super) fn text_format(
    dwrite: &IDWriteFactory,
    size: f32,
    center: bool,
    weight: DWRITE_FONT_WEIGHT,
) -> Option<IDWriteTextFormat> {
    // SAFETY: DirectWrite 工厂方法，参数为有效的字符串与枚举。
    unsafe {
        let f = dwrite
            .CreateTextFormat(
                w!("Segoe UI"),
                None,
                weight,
                DWRITE_FONT_STYLE_NORMAL,
                DWRITE_FONT_STRETCH_NORMAL,
                size,
                w!(""),
            )
            .ok()?;
        let _ = f.SetWordWrapping(DWRITE_WORD_WRAPPING_NO_WRAP);
        let _ = f.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER);
        if center {
            let _ = f.SetTextAlignment(DWRITE_TEXT_ALIGNMENT_CENTER);
        }
        let ellipsis = dwrite.CreateEllipsisTrimmingSign(&f).ok();
        let trimming = DWRITE_TRIMMING {
            granularity: DWRITE_TRIMMING_GRANULARITY_CHARACTER,
            ..Default::default()
        };
        let _ = f.SetTrimming(&trimming, ellipsis.as_ref());
        Some(f)
    }
}

/// 画一行文字（彩色字体，例如 emoji，按原色绘制）。
pub(super) fn draw_text(
    t: &ID2D1DCRenderTarget,
    text: &str,
    format: &IDWriteTextFormat,
    r: D2D_RECT_F,
    brush: &ID2D1SolidColorBrush,
) {
    let wide: Vec<u16> = text.encode_utf16().collect();
    // SAFETY: 在 BeginDraw 与 EndDraw 之间调用，参数均有效。
    unsafe {
        t.DrawText(
            &wide,
            format,
            &r,
            brush,
            D2D1_DRAW_TEXT_OPTIONS_ENABLE_COLOR_FONT | D2D1_DRAW_TEXT_OPTIONS_CLIP,
            DWRITE_MEASURING_MODE_NATURAL,
        )
    };
}

/// 把应用图标位图转为 Direct2D 位图；像素数组长度与声明的宽高不一致时为 None（交给 Direct2D 的读取会越界）。
fn icon_bitmap(t: &ID2D1DCRenderTarget, bm: Option<&Bitmap>) -> Option<ID2D1Bitmap> {
    let bm = bm.filter(|bm| {
        (bm.width as usize)
            .checked_mul(bm.height as usize)
            .and_then(|n| n.checked_mul(4))
            == Some(bm.rgba.len())
    })?;
    let bgra: Vec<u8> = bm
        .rgba
        .as_chunks::<4>()
        .0
        .iter()
        .flat_map(|p| [p[2], p[1], p[0], p[3]])
        .collect();
    let props = D2D1_BITMAP_PROPERTIES {
        pixelFormat: D2D1_PIXEL_FORMAT {
            format: DXGI_FORMAT_B8G8R8A8_UNORM,
            alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
        },
        dpiX: 96.0,
        dpiY: 96.0,
    };
    // SAFETY: 像素缓冲区为 width×height×4 字节，每行 width×4。
    unsafe {
        t.CreateBitmap(
            D2D_SIZE_U {
                width: bm.width,
                height: bm.height,
            },
            Some(bgra.as_ptr().cast()),
            bm.width * 4,
            &props,
        )
    }
    .ok()
}

/// 画应用图标：有位图时画位图，否则画灰底圆角块与应用名首字（`initial` 为首字的文字格式与颜色）。
/// 必须在 BeginDraw 与 EndDraw 之间调用。
fn draw_icon(
    t: &ID2D1DCRenderTarget,
    bm: Option<&Bitmap>,
    app_name: &str,
    r: D2D_RECT_F,
    radius: f32,
    initial: (Option<&IDWriteTextFormat>, D2D1_COLOR_F),
    alpha: f32,
) -> windows::core::Result<()> {
    // SAFETY: 调用方保证处于 BeginDraw 与 EndDraw 之间；参数均有效。
    unsafe {
        match icon_bitmap(t, bm) {
            Some(b) => t.DrawBitmap(
                &b,
                Some(&r),
                alpha,
                D2D1_BITMAP_INTERPOLATION_MODE_LINEAR,
                None,
            ),
            None => {
                let ph = D2D1_ROUNDED_RECT {
                    rect: r,
                    radiusX: radius,
                    radiusY: radius,
                };
                t.FillRoundedRectangle(
                    &ph,
                    &t.CreateSolidColorBrush(&color(0.5, 0.5, 0.5, 0.25 * alpha), None)?,
                );
                if let (Some(f), fg) = initial {
                    let first: String = app_name.chars().take(1).collect();
                    let b = t.CreateSolidColorBrush(
                        &D2D1_COLOR_F {
                            a: fg.a * alpha,
                            ..fg
                        },
                        None,
                    )?;
                    draw_text(t, &first, f, r, &b);
                }
            }
        }
    }
    Ok(())
}

/// 角标底板的宽度（物理像素）：按 `format` 实测字宽（`text_width` 为物理像素，先除以缩放 `s`）算 `pill_width`，
/// 再乘回缩放；`digits` 为窗口数。
fn badge_width(
    dwrite: &IDWriteFactory,
    text: &str,
    format: &IDWriteTextFormat,
    s: f32,
    digits: bool,
) -> f32 {
    pill_width(f64::from(text_width(dwrite, text, format) / s), digits) as f32 * s
}

/// 画状态角标（也用于窗口数）：主题 `badge` 色圆角底上的白字，`r` 为角标外框，放不下时文字末尾省略。必须在 BeginDraw 与 EndDraw 之间调用。
fn draw_badge(
    t: &ID2D1DCRenderTarget,
    text: &str,
    r: D2D_RECT_F,
    p: Paint,
    format: &IDWriteTextFormat,
    alpha: f32,
) -> windows::core::Result<()> {
    let label = D2D1_ROUNDED_RECT {
        rect: r,
        radiusX: BADGE_RADIUS as f32 * p.s,
        radiusY: BADGE_RADIUS as f32 * p.s,
    };
    let bg = D2D1_COLOR_F {
        a: p.badge.a * alpha,
        ..p.badge
    };
    // SAFETY: 调用方保证处于 BeginDraw 与 EndDraw 之间；参数均有效。
    unsafe {
        t.FillRoundedRectangle(&label, &t.CreateSolidColorBrush(&bg, None)?);
        draw_text(
            t,
            text,
            format,
            r,
            &t.CreateSolidColorBrush(&color(1.0, 1.0, 1.0, alpha), None)?,
        );
    }
    Ok(())
}

/// 新样式的绘制参数：缩放系数（逻辑单位 → 物理像素）与前景色（正文、次要文字、选中底色与描边）。
#[derive(Clone, Copy)]
struct Paint {
    s: f32,
    fg: D2D1_COLOR_F,
    fg2: D2D1_COLOR_F,
    /// 选中行或卡的描边。
    ring: D2D1_COLOR_F,
    /// 选中行或卡的填充。
    ring_fill: D2D1_COLOR_F,
    /// 角标底板。
    badge: D2D1_COLOR_F,
    /// 外轮廓色，也用于标签列表段头的细线。
    outline: D2D1_COLOR_F,
}

/// 标题列表样式（必须在 BeginDraw 与 EndDraw 之间调用）：行的位置取排布（逻辑单位乘 `s`）；行内左侧小图标，
/// 标题（16）与应用名（13）两行，角标为右侧圆角标签，无窗口应用半透明；底部为 Q 提示或按键提示。只画可见行。
fn draw_list(
    t: &ID2D1DCRenderTarget,
    dwrite: &IDWriteFactory,
    model: &OverlayModel,
    l: &PanelLayout,
    icons: &[Option<Arc<Bitmap>>],
    p: Paint,
) -> windows::core::Result<()> {
    let s = p.s;
    let title_fmt = text_format(dwrite, 16.0 * s, false, DWRITE_FONT_WEIGHT_NORMAL);
    let app_fmt = text_format(dwrite, 13.0 * s, false, DWRITE_FONT_WEIGHT_NORMAL);
    let initial_fmt = text_format(dwrite, 16.0 * s, true, DWRITE_FONT_WEIGHT_NORMAL);
    let badge_fmt = text_format(dwrite, 11.0 * s, true, DWRITE_FONT_WEIGHT_NORMAL);
    // SAFETY: 调用方保证处于 BeginDraw 与 EndDraw 之间；参数均有效。
    unsafe {
        let brush = |c: D2D1_COLOR_F| t.CreateSolidColorBrush(&c, None);
        for (i, (tile, b)) in model.tiles.iter().zip(&l.items).enumerate() {
            let Some(b) = b else { continue };
            let (x, y, w, h) = (
                b.frame.x as f32 * s,
                b.frame.y as f32 * s,
                b.frame.w as f32 * s,
                b.frame.h as f32 * s,
            );
            let alpha = if tile.dimmed { 0.5 } else { 1.0 };
            if i == model.selected {
                let row = D2D1_ROUNDED_RECT {
                    rect: rect_f(x, y, w, h),
                    radiusX: 10.0 * s,
                    radiusY: 10.0 * s,
                };
                t.FillRoundedRectangle(&row, &brush(p.ring_fill)?);
                t.DrawRoundedRectangle(&row, &brush(p.ring)?, 2.0 * s, None);
            }
            let pad = ((ROW_H - LIST_ICON) / 2.0) as f32 * s;
            let side = LIST_ICON as f32 * s;
            draw_icon(
                t,
                icons.get(i).and_then(|b| b.as_deref()),
                &tile.app_name,
                rect_f(x + pad, y + pad, side, side),
                6.0 * s,
                (initial_fmt.as_ref(), p.fg),
                alpha,
            )?;
            // 状态角标在最右，窗口数在它左边、间隔 6（没有角标时占角标的位置）；标题宽度扣到最左一个之前 8。
            let mut edge = x + w - pad;
            let mut right = edge;
            let count = (tile.windows >= 2).then(|| tile.windows.to_string());
            if let Some(f) = &badge_fmt {
                let pills = tile
                    .badge
                    .map(|b| (b, false))
                    .into_iter()
                    .chain(count.as_deref().map(|c| (c, true)));
                for (text, digits) in pills {
                    let (bw, bh) = (badge_width(dwrite, text, f, s, digits), BADGE_H as f32 * s);
                    let r = rect_f(edge - bw, y + (h - bh) / 2.0, bw, bh);
                    note_badge(i, &r, false);
                    draw_badge(t, text, r, p, f, alpha)?;
                    edge -= bw + 6.0 * s;
                    right = edge - 2.0 * s;
                }
            }
            let tx = x + pad + side + 12.0 * s;
            let tw = (right - tx).max(0.0);
            let (first, second) = match (tile.title.is_empty(), tile.dimmed) {
                (false, _) => (tile.title.as_str(), tile.app_name.as_str()),
                (true, true) => (
                    tile.app_name.as_str(),
                    tabtile_core::i18n::NO_WINDOWS.text(model.lang),
                ),
                (true, false) => (tile.app_name.as_str(), tile.app_name.as_str()),
            };
            if let Some(f) = &title_fmt {
                draw_text(
                    t,
                    first,
                    f,
                    rect_f(tx, y + 7.0 * s, tw, 21.0 * s),
                    &brush(p.fg)?,
                );
            }
            if let Some(f) = &app_fmt {
                draw_text(
                    t,
                    second,
                    f,
                    rect_f(tx, y + 28.0 * s, tw, 17.0 * s),
                    &brush(p.fg2)?,
                );
            }
        }
    }
    draw_footer(
        t,
        dwrite,
        model,
        l.footer_y.map(|y| y as f32 * s),
        l.width as f32 * s,
        p,
    )
}

/// 描若干折线（每条一串点，物理像素）：`width` 宽、`c` 色，圆头圆角，不填充。必须在 BeginDraw 与 EndDraw 之间调用。
fn stroke(
    t: &ID2D1DCRenderTarget,
    strokes: &[&[(f32, f32)]],
    width: f32,
    c: D2D1_COLOR_F,
) -> windows::core::Result<()> {
    let pt = |(x, y): (f32, f32)| Vector2 { X: x, Y: y };
    // SAFETY: 调用方保证处于 BeginDraw 与 EndDraw 之间；工厂取自同一绘制目标，几何在 Close 之后才使用。
    unsafe {
        let factory = t.GetFactory()?;
        let path = factory.CreatePathGeometry()?;
        let sink = path.Open()?;
        for points in strokes {
            let Some((&first, rest)) = points.split_first() else {
                continue;
            };
            sink.BeginFigure(pt(first), D2D1_FIGURE_BEGIN_HOLLOW);
            sink.AddLines(&rest.iter().map(|&p| pt(p)).collect::<Vec<_>>());
            sink.EndFigure(D2D1_FIGURE_END_OPEN);
        }
        sink.Close()?;
        let style = factory.CreateStrokeStyle(
            &D2D1_STROKE_STYLE_PROPERTIES {
                startCap: D2D1_CAP_STYLE_ROUND,
                endCap: D2D1_CAP_STYLE_ROUND,
                lineJoin: D2D1_LINE_JOIN_ROUND,
                ..Default::default()
            },
            None,
        )?;
        t.DrawGeometry(&path, &t.CreateSolidColorBrush(&c, None)?, width, &style);
    }
    Ok(())
}

/// 标签列表（必须在 BeginDraw 与 EndDraw 之间调用），元素与 macOS 相同，位置取排布（逻辑单位乘 `s`）：顶部条左侧为
/// 浏览器图标与“… 标签页”（16 半粗），右侧为位置（13 号次文字色）；段头为窗口轮廓、名称（13 中等）、细线与标签数
/// （12 号次文字色）；标签行左右各留 12，依次为序号（13 号右对齐，列宽按全部行中最长序号实测、不小于 22，选中行用
/// 选中色）、间距 14、标题（15 号，放不下时中间省略）、已知当前标签的行尾对勾与“当前”（12 号次文字色）；选中行 2 宽
/// 描边加浅填充；溢出时右内边距里有滚动条；底部为提示行。只画可见行，画出的部件名记到 `PARTS`（见 `overlay_parts`）。
fn draw_tabs(
    t: &ID2D1DCRenderTarget,
    dwrite: &IDWriteFactory,
    model: &OverlayModel,
    l: &PanelLayout,
    icons: &[Option<Arc<Bitmap>>],
    p: Paint,
) -> windows::core::Result<()> {
    let s = p.s;
    let px = |v: f64| v as f32 * s;
    let footer =
        |t: &ID2D1DCRenderTarget| draw_footer(t, dwrite, model, l.footer_y.map(px), px(l.width), p);
    let fmt = |size: f32, weight| text_format(dwrite, size * s, false, weight);
    let formats = (|| {
        Some((
            fmt(16.0, DWRITE_FONT_WEIGHT_SEMI_BOLD)?,
            fmt(13.0, DWRITE_FONT_WEIGHT_NORMAL)?,
            fmt(13.0, DWRITE_FONT_WEIGHT_MEDIUM)?,
            fmt(12.0, DWRITE_FONT_WEIGHT_NORMAL)?,
            fmt(15.0, DWRITE_FONT_WEIGHT_NORMAL)?,
            fmt(12.0, DWRITE_FONT_WEIGHT_SEMI_BOLD)?,
        ))
    })();
    let (Some(view), Some((head_f, f13, section_f, f12, title_f, group_f))) =
        (model.tabs.as_ref(), formats)
    else {
        return footer(t);
    };
    let part = |name: String| PARTS.with_borrow_mut(|parts| parts.push(name));
    let width = |text: &str, f: &IDWriteTextFormat| text_width(dwrite, text, f).ceil();
    // SAFETY: 调用方保证处于 BeginDraw 与 EndDraw 之间；参数均有效。
    unsafe {
        let brush = |c: D2D1_COLOR_F| t.CreateSolidColorBrush(&c, None);

        // 顶部条：图标 30、间距 10、标题；位置右对齐，标题宽度扣到位置之前 12。
        let (pad, head_h) = (px(PADDING), px(TABS_HEAD_H));
        draw_icon(
            t,
            icons.first().and_then(|b| b.as_deref()),
            model.tiles.first().map_or("", |x| x.app_name.as_str()),
            rect_f(pad, pad, head_h, head_h),
            7.0 * s,
            (
                text_format(dwrite, 16.0 * s, true, DWRITE_FONT_WEIGHT_NORMAL).as_ref(),
                p.fg,
            ),
            1.0,
        )?;
        let right = px(l.width) - pad;
        let pos_w = width(&view.position, &f13);
        draw_text(
            t,
            &view.position,
            &f13,
            rect_f(right - pos_w, pad, pos_w, head_h),
            &brush(p.fg2)?,
        );
        part("position".into());
        let head_x = pad + head_h + 10.0 * s;
        draw_text(
            t,
            &view.heading,
            &head_f,
            rect_f(
                head_x,
                pad,
                (right - pos_w - 12.0 * s - head_x).max(0.0),
                head_h,
            ),
            &brush(p.fg)?,
        );
        part("heading".into());

        // 序号列按全部行中最长的序号定宽；组名行与标签标题都从序号列之后起。
        let mut info = vec![(None, false, false); model.tiles.len()];
        for line in &view.lines {
            if let TabLine::Tab {
                tile,
                number,
                active,
                indent,
            } = line
                && let Some(slot) = info.get_mut(*tile)
            {
                *slot = (*number, *active, *indent);
            }
        }
        let longest = info.iter().filter_map(|(n, _, _)| *n).max().unwrap_or(1);
        let num_w = width(&longest.to_string(), &f13).max(22.0 * s);
        let active_text = tabtile_core::i18n::TAB_ACTIVE.text(model.lang);
        let active_w = width(active_text, &f12);

        // 段头：窗口轮廓 16、间距 8、名称；标签数右对齐；名称与标签数之间是细线（两侧各留 10）。
        // 组名行：组名（主文字色加粗）与标签数（次要色）放进中性浅底胶囊（高 `GROUP_CHIP_H`、左右内边距 8、两者间隔 6），
        // 胶囊内文字与未分组标签的标题左对齐；与普通标签的区别只靠底色与字重，不用强调色（强调色只给选中框）。
        let title_col = 12.0 * s + num_w + 14.0 * s;
        for &(li, b) in &l.sections {
            let (label, count) = match view.lines.get(li) {
                Some(TabLine::Section { label, count }) => (label, count),
                Some(TabLine::Group { label, count }) => {
                    let (x, y, w, h) = (px(b.x), px(b.y), px(b.w), px(b.h));
                    let x0 = x + title_col;
                    let count_w = width(count, &f12);
                    let label_w = width(label, &group_f)
                        .min(x + w - 12.0 * s - 8.0 * s - count_w - 6.0 * s - x0)
                        .max(0.0);
                    let chip_h = px(GROUP_CHIP_H);
                    let chip = D2D1_ROUNDED_RECT {
                        rect: rect_f(
                            x0 - 8.0 * s,
                            y + (h - chip_h) / 2.0,
                            8.0 * s + label_w + 6.0 * s + count_w + 8.0 * s,
                            chip_h,
                        ),
                        radiusX: chip_h / 2.0,
                        radiusY: chip_h / 2.0,
                    };
                    t.FillRoundedRectangle(&chip, &brush(D2D1_COLOR_F { a: 0.10, ..p.fg })?);
                    draw_text(t, label, &group_f, rect_f(x0, y, label_w, h), &brush(p.fg)?);
                    part(format!("group:{li}"));
                    let cx = x0 + label_w + 6.0 * s;
                    draw_text(t, count, &f12, rect_f(cx, y, count_w, h), &brush(p.fg2)?);
                    part(format!("count:{li}"));
                    continue;
                }
                _ => continue,
            };
            let (x, y, w, h) = (px(b.x), px(b.y), px(b.w), px(b.h));
            let (gx, gy) = (x + 12.0 * s, y + (h - 14.0 * s) / 2.0);
            let outline = D2D1_ROUNDED_RECT {
                rect: rect_f(gx + 0.5 * s, gy + 0.5 * s, 15.0 * s, 13.0 * s),
                radiusX: 2.5 * s,
                radiusY: 2.5 * s,
            };
            let glyph = brush(p.fg2)?;
            t.DrawRoundedRectangle(&outline, &glyph, 1.2 * s, None);
            t.DrawLine(
                Vector2 {
                    X: gx + 0.5 * s,
                    Y: gy + 4.5 * s,
                },
                Vector2 {
                    X: gx + 15.5 * s,
                    Y: gy + 4.5 * s,
                },
                &glyph,
                1.2 * s,
                None,
            );
            let label_x = gx + 16.0 * s + 8.0 * s;
            let count_w = if count.is_empty() {
                0.0
            } else {
                width(count, &f12)
            };
            let count_x = x + w - 12.0 * s - count_w;
            let label_w = width(label, &section_f)
                .min(count_x - 20.0 * s - label_x)
                .max(0.0);
            draw_text(
                t,
                label,
                &section_f,
                rect_f(label_x, y, label_w, h),
                &brush(p.fg)?,
            );
            part(format!("section:{li}"));
            if !count.is_empty() {
                draw_text(t, count, &f12, rect_f(count_x, y, count_w, h), &glyph);
                part(format!("count:{li}"));
            }
            let (rx0, rx1) = (
                label_x + label_w + 10.0 * s,
                if count.is_empty() {
                    x + w - 12.0 * s
                } else {
                    count_x - 10.0 * s
                },
            );
            if rx1 > rx0 {
                t.FillRectangle(
                    &rect_f(rx0, (y + h / 2.0).round(), rx1 - rx0, 1.0),
                    &brush(p.outline)?,
                );
            }
        }

        // 组内竖线：宽 2，中心对准胶囊左端圆弧的切点（标题列右侧 2），先于标签行画，选中框盖在它上面。
        let rail_fill = brush(D2D1_COLOR_F { a: 0.45, ..p.fg2 })?;
        for &(start, top, bottom) in &l.rails {
            let rail = D2D1_ROUNDED_RECT {
                rect: rect_f(pad + title_col + s, px(top), 2.0 * s, px(bottom - top)),
                radiusX: s,
                radiusY: s,
            };
            t.FillRoundedRectangle(&rail, &rail_fill);
            part(format!("rail:{start}"));
        }

        for (i, (tile, b)) in model.tiles.iter().zip(&l.items).enumerate() {
            let Some(b) = b else { continue };
            let (x, y, w, h) = (px(b.frame.x), px(b.frame.y), px(b.frame.w), px(b.frame.h));
            let selected = i == model.selected;
            if selected {
                let row = D2D1_ROUNDED_RECT {
                    rect: rect_f(x, y, w, h),
                    radiusX: 10.0 * s,
                    radiusY: 10.0 * s,
                };
                t.FillRoundedRectangle(&row, &brush(p.ring_fill)?);
                t.DrawRoundedRectangle(&row, &brush(p.ring)?, 2.0 * s, None);
            }
            part(format!("tab:{i}"));
            let (number, active, indent) = info[i];
            if let Some(n) = number {
                let text = n.to_string();
                let nw = width(&text, &f13);
                draw_text(
                    t,
                    &text,
                    &f13,
                    rect_f(x + 12.0 * s + num_w - nw, y, nw, h),
                    &brush(if selected { p.ring } else { p.fg2 })?,
                );
                part(format!("number:{i}"));
            }
            let mut text_right = x + w - 12.0 * s;
            if active {
                let label_x = x + w - 12.0 * s - active_w;
                draw_text(
                    t,
                    active_text,
                    &f12,
                    rect_f(label_x, y, active_w, h),
                    &brush(p.fg2)?,
                );
                let (cx, cy) = (label_x - 4.0 * s - 14.0 * s, y + (h - 14.0 * s) / 2.0);
                let at = |u: f32, v: f32| (cx + u * s, cy + v * s);
                stroke(
                    t,
                    &[&[at(2.5, 7.5), at(5.5, 10.5), at(11.5, 3.5)]],
                    1.5 * s,
                    p.fg2,
                )?;
                part(format!("check:{i}"));
                text_right = cx - 12.0 * s;
            }
            let title_x = x + title_col + if indent { px(GROUP_INDENT) } else { 0.0 };
            let title_w = (text_right - title_x).max(0.0);
            let title = middle_ellipsis(&tile.title, f64::from(title_w), |t| {
                f64::from(text_width(dwrite, t, &title_f))
            });
            draw_text(
                t,
                &title,
                &title_f,
                rect_f(title_x, y, title_w, h),
                &brush(p.fg)?,
            );
        }

        if let Some(b) = l.scroll_thumb {
            let thumb = D2D1_ROUNDED_RECT {
                rect: rect_f(px(b.x), px(b.y), px(b.w), px(b.h)),
                radiusX: px(b.w) / 2.0,
                radiusY: px(b.w) / 2.0,
            };
            t.FillRoundedRectangle(&thumb, &brush(D2D1_COLOR_F { a: 0.45, ..p.fg2 })?);
            part("thumb".into());
        }
    }
    footer(t)
}

/// 面板顶部的标题行（必须在 BeginDraw 与 EndDraw 之间调用）：16 号中等字重、主文字色、居中，超宽时末尾省略；
/// `width` 为面板宽（物理像素）。应用图标与缩略图样式共用。
fn draw_title(
    t: &ID2D1DCRenderTarget,
    dwrite: &IDWriteFactory,
    text: &str,
    width: f32,
    p: Paint,
) -> windows::core::Result<()> {
    let s = p.s;
    let Some(f) = text_format(dwrite, 16.0 * s, true, DWRITE_FONT_WEIGHT_MEDIUM) else {
        return Ok(());
    };
    let pad = PADDING as f32 * s;
    // SAFETY: 调用方保证处于 BeginDraw 与 EndDraw 之间；参数均有效。
    let brush = unsafe { t.CreateSolidColorBrush(&p.fg, None) }?;
    draw_text(
        t,
        text,
        &f,
        rect_f(pad, pad, width - 2.0 * pad, TITLE_H as f32 * s),
        &brush,
    );
    Ok(())
}

/// 面板底部一行（必须在 BeginDraw 与 EndDraw 之间调用，三种样式共用）：Q 的确认提示优先，否则按键提示，
/// 模型要求时（`arrows`）按键提示前画上下箭头、有 `window_hint` 时提示后再接左右箭头与第二段文字，整组居中；
/// `y` 为这一行的顶边、`width` 为面板宽（均为物理像素），`y` 为 None 时不画。
fn draw_footer(
    t: &ID2D1DCRenderTarget,
    dwrite: &IDWriteFactory,
    model: &OverlayModel,
    y: Option<f32>,
    width: f32,
    p: Paint,
) -> windows::core::Result<()> {
    let s = p.s;
    let (text, size, c) = match (&model.prompt, model.hint) {
        (Some(prompt), _) => (prompt.as_str(), 13.0, p.fg),
        (None, Some(hint)) => (hint, 12.0, p.fg2),
        (None, None) => return Ok(()),
    };
    let (Some(y), Some(f)) = (
        y,
        text_format(dwrite, size * s, true, DWRITE_FONT_WEIGHT_NORMAL),
    ) else {
        return Ok(());
    };
    let pad = PADDING as f32 * s;
    let line_h = LINE_H as f32 * s;
    // SAFETY: 调用方保证处于 BeginDraw 与 EndDraw 之间；参数均有效。
    let brush = unsafe { t.CreateSolidColorBrush(&c, None) }?;
    let leading = text_format(dwrite, size * s, false, DWRITE_FONT_WEIGHT_NORMAL);
    match leading.filter(|_| model.prompt.is_none() && model.arrows) {
        // 箭头与文字作为一组居中：组宽 = 上下箭头 + 与文字的间距 + 实测字宽；有 `window_hint` 时再接段间距、
        // 左右箭头、与文字的间距和第二段字宽。放不下时截短最后一段文字。
        Some(lf) => {
            let (w, h, d) = (ARROW_W * s, ARROW_H * s, (ARROW_W + ARROW_GAP) * s);
            let arrows_w = w + d;
            let side_w = 2.0 * h + ARROW_GAP * s;
            let (gap, seg) = (ARROW_TEXT_GAP * s, HINT_SEGMENT_GAP * s);
            let extra = model.window_hint.map_or(0.0, |_| seg + side_w + gap);
            let room = width - 2.0 * pad - arrows_w - gap - extra;
            let tw = text_width(dwrite, text, &lf).ceil().min(room);
            let sw = model.window_hint.map_or(0.0, |second| {
                text_width(dwrite, second, &lf)
                    .ceil()
                    .min((room - tw).max(0.0))
            });
            let x = ((width - (arrows_w + gap + tw + extra + sw)) / 2.0).round();
            let top = y + (line_h - h) / 2.0;
            let m = ARROW_LINE * s / 2.0;
            let at = |u: f32, v: f32| (x + u, top + v);
            stroke(
                t,
                &[
                    &[at(w / 2.0, h - m), at(w / 2.0, m)],
                    &[at(m, w / 2.0), at(w / 2.0, m), at(w - m, w / 2.0)],
                    &[at(d + w / 2.0, m), at(d + w / 2.0, h - m)],
                    &[
                        at(d + m, h - w / 2.0),
                        at(d + w / 2.0, h - m),
                        at(d + w - m, h - w / 2.0),
                    ],
                ],
                ARROW_LINE * s,
                c,
            )?;
            PARTS.with_borrow_mut(|parts| parts.push("arrows".to_owned()));
            draw_text(
                t,
                text,
                &lf,
                rect_f(x + arrows_w + gap, y, tw, line_h),
                &brush,
            );
            if let Some(second) = model.window_hint {
                // 左右箭头：横放的两支，组宽 side_w、高 w，左支箭头朝左、右支朝右。
                let sx = x + arrows_w + gap + tw + seg;
                let d = h + ARROW_GAP * s;
                let top = y + (line_h - w) / 2.0;
                let at = |u: f32, v: f32| (sx + u, top + v);
                stroke(
                    t,
                    &[
                        &[at(h - m, w / 2.0), at(m, w / 2.0)],
                        &[at(w / 2.0, m), at(m, w / 2.0), at(w / 2.0, w - m)],
                        &[at(d + m, w / 2.0), at(d + h - m, w / 2.0)],
                        &[
                            at(d + h - w / 2.0, m),
                            at(d + h - m, w / 2.0),
                            at(d + h - w / 2.0, w - m),
                        ],
                    ],
                    ARROW_LINE * s,
                    c,
                )?;
                draw_text(
                    t,
                    second,
                    &lf,
                    rect_f(sx + side_w + gap, y, sw, line_h),
                    &brush,
                );
                PARTS.with_borrow_mut(|parts| {
                    parts.push("window-arrows".to_owned());
                    parts.push("window-hint".to_owned());
                });
            }
        }
        None => draw_text(
            t,
            text,
            &f,
            rect_f(pad, y, width - 2.0 * pad, line_h),
            &brush,
        ),
    }
    let part = if model.prompt.is_some() {
        "prompt"
    } else {
        "hint"
    };
    PARTS.with_borrow_mut(|parts| parts.push(part.to_owned()));
    Ok(())
}

/// 一行文字按 `format` 排出的宽度（物理像素）；量不出时为 f32::MAX（调用方再截到可用宽度）。
/// 量宽前把排版改为左对齐：居中格式在 f32::MAX 宽度下量出的宽度为 0。
fn text_width(dwrite: &IDWriteFactory, text: &str, format: &IDWriteTextFormat) -> f32 {
    let wide: Vec<u16> = text.encode_utf16().collect();
    // SAFETY: DirectWrite 工厂方法，参数为有效的字符串与格式；输出结构体有效。
    unsafe {
        dwrite
            .CreateTextLayout(&wide, format, f32::MAX, f32::MAX)
            .and_then(|layout| {
                layout.SetTextAlignment(DWRITE_TEXT_ALIGNMENT_LEADING)?;
                let mut m = DWRITE_TEXT_METRICS::default();
                layout.GetMetrics(&mut m)?;
                Ok(m.widthIncludingTrailingWhitespace)
            })
            .unwrap_or(f32::MAX)
    }
}

/// 缩略图样式（必须在 BeginDraw 与 EndDraw 之间调用）：卡片与预览框的位置取排布（逻辑单位乘 `s`）。
/// 面板顶部为选中窗口的标题；卡片上方是预览框，下方一行只有选中项居中显示应用图标、应用名与角标，
/// 未选中项只在有状态时显示角标。预览框里由 DWM 画实时缩略图，`live[i]` 为假的项画居中的大号应用图标
/// （边长取预览宽高较小者的 0.6）。底部为 Q 提示或按键提示。只画可见项。
fn draw_thumbs(
    t: &ID2D1DCRenderTarget,
    dwrite: &IDWriteFactory,
    model: &OverlayModel,
    l: &PanelLayout,
    icons: &[Option<Arc<Bitmap>>],
    p: Paint,
    live: &[bool],
) -> windows::core::Result<()> {
    let s = p.s;
    draw_title(t, dwrite, &model.title, l.width as f32 * s, p)?;
    let name_fmt = text_format(dwrite, 13.0 * s, false, DWRITE_FONT_WEIGHT_NORMAL);
    let head_initial = text_format(dwrite, 14.0 * s, true, DWRITE_FONT_WEIGHT_NORMAL);
    let badge_fmt = text_format(dwrite, 11.0 * s, true, DWRITE_FONT_WEIGHT_NORMAL);
    // SAFETY: 调用方保证处于 BeginDraw 与 EndDraw 之间；参数均有效。
    unsafe {
        let brush = |c: D2D1_COLOR_F| t.CreateSolidColorBrush(&c, None);
        for (i, (tile, item)) in model.tiles.iter().zip(&l.items).enumerate() {
            let Some((frame, pv)) = item
                .as_ref()
                .and_then(|b| b.preview.map(|pv| (b.frame, pv)))
            else {
                continue;
            };
            let (x, y, w, h) = (
                frame.x as f32 * s,
                frame.y as f32 * s,
                frame.w as f32 * s,
                frame.h as f32 * s,
            );
            let alpha = if tile.dimmed { 0.5 } else { 1.0 };
            let card = D2D1_ROUNDED_RECT {
                rect: rect_f(x, y, w, h),
                radiusX: 20.0 * s,
                radiusY: 20.0 * s,
            };
            if i == model.selected {
                t.FillRoundedRectangle(&card, &brush(p.ring_fill)?);
                t.DrawRoundedRectangle(&card, &brush(p.ring)?, 3.0 * s, None);
            }
            let (pad, head) = (CARD_PAD as f32 * s, CARD_HEAD as f32 * s);
            let bm = icons.get(i).and_then(|b| b.as_deref());
            let (px, py, pw, ph) = (
                pv.x as f32 * s,
                pv.y as f32 * s,
                pv.w as f32 * s,
                pv.h as f32 * s,
            );
            // 预览下方一行：整组按自身宽度在卡片内居中；应用名放不下时末尾省略，图标与角标留在行内。
            let line_y = py + ph + CARD_HEAD_GAP as f32 * s;
            // 窗口数排在应用名之后、状态角标之前（间隔 6），底板按实测字宽。一行放不下时先省略应用名，
            // 名称剩余宽度不足 NAME_MIN_W 时连同名称间距一起收起，再把状态文字截断到剩余宽度；窗口数始终完整。
            let count = (tile.windows >= 2).then(|| tile.windows.to_string());
            let pill_w = |text: &str, digits: bool| {
                badge_fmt
                    .as_ref()
                    .map_or(0.0, |bf| badge_width(dwrite, text, bf, s, digits))
            };
            let avail = w - 2.0 * pad;
            if i == model.selected {
                if let Some(f) = &name_fmt {
                    let count_w = count.as_deref().map_or(0.0, |c| 6.0 * s + pill_w(c, true));
                    let lead = head + count_w;
                    let reserve = tile.badge.map_or(0.0, |b| {
                        (6.0 * s + pill_w(b, false)).min((avail - lead).max(0.0))
                    });
                    let room = avail - lead - reserve - 8.0 * s;
                    let (nw, name_gap) = if room < NAME_MIN_W as f32 * s {
                        (0.0, 0.0)
                    } else {
                        (text_width(dwrite, &tile.app_name, f).min(room), 8.0 * s)
                    };
                    let group = head + name_gap + nw + count_w + reserve;
                    let gx = x + (w - group) / 2.0;
                    draw_icon(
                        t,
                        bm,
                        &tile.app_name,
                        rect_f(gx, line_y, head, head),
                        6.0 * s,
                        (head_initial.as_ref(), p.fg),
                        alpha,
                    )?;
                    draw_text(
                        t,
                        &tile.app_name,
                        f,
                        rect_f(gx + head + name_gap, line_y, nw, head),
                        &brush(p.fg)?,
                    );
                    if let (Some(c), Some(bf)) = (&count, &badge_fmt) {
                        let cx = gx + head + name_gap + nw + 6.0 * s;
                        let r = rect_f(cx, line_y + 5.0 * s, count_w - 6.0 * s, 18.0 * s);
                        note_badge(i, &r, false);
                        draw_badge(t, c, r, p, bf, alpha)?;
                    }
                    if let (Some(badge), Some(bf)) = (tile.badge, &badge_fmt) {
                        let bw = (reserve - 6.0 * s).max(0.0);
                        let r = rect_f(gx + group - bw, line_y + 5.0 * s, bw, 18.0 * s);
                        note_badge(i, &r, true);
                        draw_badge(t, badge, r, p, bf, alpha)?;
                    }
                }
            } else if let Some(bf) = &badge_fmt {
                // 未选中卡：窗口数与状态角标并排居中。
                let cw = count.as_deref().map_or(0.0, |c| pill_w(c, true));
                let gap = if count.is_some() && tile.badge.is_some() {
                    6.0 * s
                } else {
                    0.0
                };
                let bw = tile
                    .badge
                    .map_or(0.0, |b| pill_w(b, false).min((avail - cw - gap).max(0.0)));
                let x0 = x + (w - (cw + gap + bw)) / 2.0;
                if let Some(c) = &count {
                    let r = rect_f(x0, line_y + 5.0 * s, cw, 18.0 * s);
                    note_badge(i, &r, false);
                    draw_badge(t, c, r, p, bf, alpha)?;
                }
                if let Some(badge) = tile.badge {
                    let r = rect_f(x0 + cw + gap, line_y + 5.0 * s, bw, 18.0 * s);
                    note_badge(i, &r, true);
                    draw_badge(t, badge, r, p, bf, alpha)?;
                }
            }
            let preview = D2D1_ROUNDED_RECT {
                rect: rect_f(px, py, pw, ph),
                radiusX: 10.0 * s,
                radiusY: 10.0 * s,
            };
            t.FillRoundedRectangle(&preview, &brush(color(0.5, 0.5, 0.5, 0.12 * alpha))?);
            if !live.get(i).copied().unwrap_or(false) {
                let side = pw.min(ph) * 0.6;
                let initial = text_format(dwrite, side * 0.5, true, DWRITE_FONT_WEIGHT_NORMAL);
                draw_icon(
                    t,
                    bm,
                    &tile.app_name,
                    rect_f(px + (pw - side) / 2.0, py + (ph - side) / 2.0, side, side),
                    side * 2.0 / 15.0,
                    (initial.as_ref(), p.fg),
                    alpha,
                )?;
            }
        }
    }
    draw_footer(
        t,
        dwrite,
        model,
        l.footer_y.map(|y| y as f32 * s),
        l.width as f32 * s,
        p,
    )
}

/// 显示或更新浮层，居中于 `model.screen`；返回已可见时刻（`now_ms`），创建或绘制失败时为 None。必须在主线程调用。
pub(crate) fn show(model: &OverlayModel, icons: &[Option<Arc<Bitmap>>]) -> Option<u64> {
    OVERLAY.with_borrow_mut(|slot| {
        if slot.is_none() {
            *slot = create();
        }
        let Some(o) = slot.as_mut() else {
            log::error!("overlay: 创建浮层窗口失败");
            return None;
        };
        match render(o, model, icons) {
            Ok(()) => Some(super::now_ms()),
            Err(e) => {
                // 丢弃本次的绘制表面：下次显示重新创建，不复用可能已失效的绘制目标。本次已注册的 DWM 缩略图一并注销：
                // 控制器随后结束会话，浮层没显示过就不会走隐藏路径。
                log::error!("overlay: 绘制失败：{e}");
                o.surface = None;
                o.thumbs.clear();
                o.preview_frames.clear();
                o.kinds.clear();
                None
            }
        }
    })
}

/// 按模型排布并绘制，更新分层窗口并显示在最上层（不激活）。
fn render(
    o: &mut Overlay,
    model: &OverlayModel,
    icons: &[Option<Arc<Bitmap>>],
) -> windows::core::Result<()> {
    let s = model.scale.max(0.5) as f32;
    // 标题列表与缩略图样式按排布绘制并接管滚轮。
    let styled = model
        .layout
        .as_ref()
        .filter(|_| model.style != Style::Icons);
    let (tile, gap, pad) = (TILE as f32 * s, GAP as f32 * s, PADDING as f32 * s);
    let n = model.tiles.len().max(1);
    let cols = model.columns.clamp(1, n);
    // 应用图标样式的可见行：屏幕放不下全部行时只画其中一页，其余项不画也不参与命中。
    let (first_row, rows) = icons_view(model);
    let tiles_w = cols as f32 * tile + (cols - 1) as f32 * gap;
    // 应用图标样式的底部一行：有按键提示或 Q 提示时才占位。
    let has_footer = model.hint.is_some() || model.prompt.is_some();
    let (width, height) = match styled {
        Some(l) => ((l.width as f32 * s).ceil(), (l.height as f32 * s).ceil()),
        None => (
            (tiles_w + 2.0 * pad).max(MIN_WIDTH * s).ceil(),
            (icons_height(rows, has_footer) as f32 * s).ceil(),
        ),
    };
    let size = (width as i32, height as i32);
    // 垂直方向居中所依据的高度：新样式为面板自身的高度；应用图标样式为带底部一行时的高度，底部一行出现或消失时
    // 面板只在下方伸缩，图标格在屏幕上的位置不变（否则指针不动时格子会换行，原地点击切到别的项）。
    // 模型带 `top`（标签列表）时上沿为 `screen.y + top × 缩放`，关掉一行后面板只在下方收缩。
    let anchor_h = match styled {
        Some(_) => size.1,
        None => (icons_height(rows, true) as f32 * s).ceil() as i32,
    };
    let screen = model.screen;
    let frame = Rect {
        x: screen.x + (screen.w - size.0) / 2,
        y: screen.y
            + model.top.map_or((screen.h - anchor_h) / 2, |top| {
                (top as f32 * s).round() as i32
            }),
        w: size.0,
        h: size.1,
    };
    // 缩略图样式：先同步可见且可截取的项的 DWM 缩略图（目标为预览框，物理像素），失败的项随后画大号图标。
    let mut live = vec![false; model.tiles.len()];
    let mut want: Vec<(usize, HWND, RECT)> = Vec::new();
    BADGES.with_borrow_mut(Vec::clear);
    PARTS.with_borrow_mut(Vec::clear);
    o.kinds.clear();
    o.preview_frames.clear();
    match styled {
        Some(l) if model.style == Style::Thumbnails => {
            let px = |v: f64| (v as f32 * s).round() as i32;
            o.preview_frames = l
                .items
                .iter()
                .map(|b| {
                    b.as_ref().and_then(|b| b.preview).map(|p| Rect {
                        x: px(p.x),
                        y: px(p.y),
                        w: px(p.x + p.w) - px(p.x),
                        h: px(p.y + p.h) - px(p.y),
                    })
                })
                .collect();
            want = model
                .tiles
                .iter()
                .zip(&o.preview_frames)
                .enumerate()
                .filter_map(|(i, (tile, r))| {
                    let (k, r) = (tile.window?, (*r)?);
                    Some((
                        i,
                        HWND(k as usize as *mut _),
                        RECT {
                            left: r.x,
                            top: r.y,
                            right: r.x + r.w,
                            bottom: r.y + r.h,
                        },
                    ))
                })
                .collect();
            let dest = o.hwnd;
            for (i, ok) in o.thumbs.sync(dest, &want) {
                live[i] = ok;
            }
            o.kinds = l
                .items
                .iter()
                .enumerate()
                .map(|(i, b)| {
                    b.as_ref().map(|_| {
                        if live[i] {
                            PreviewKind::Thumbnail
                        } else {
                            PreviewKind::Icon
                        }
                    })
                })
                .collect();
        }
        Some(l) => {
            o.thumbs.clear();
            o.kinds = l
                .items
                .iter()
                .map(|b| b.as_ref().map(|_| PreviewKind::Icon))
                .collect();
        }
        None => o.thumbs.clear(),
    }
    if o.surface.as_ref().is_none_or(|sf| sf.size != size) {
        o.surface = None;
        o.surface = create_surface(&o.d2d, size);
    }
    let Some(sf) = o.surface.as_ref() else {
        return Err(windows::core::Error::from_thread());
    };
    let t = &sf.target;
    let th = theme();
    let (fg, fg2, ring, ring_fill) = (d2d(th.fg), d2d(th.fg2), d2d(th.ring), d2d(th.ring_fill));
    let palette = Paint {
        s,
        fg,
        fg2,
        ring,
        ring_fill,
        badge: d2d(th.badge),
        outline: d2d(th.outline),
    };
    // 应用图标样式里选中项下方的应用名：13 号、居中。
    let name_fmt = text_format(&o.dwrite, 13.0 * s, true, DWRITE_FONT_WEIGHT_NORMAL);
    let initial_fmt = text_format(&o.dwrite, 64.0 * s, true, DWRITE_FONT_WEIGHT_NORMAL);
    let badge_fmt = text_format(&o.dwrite, 11.0 * s, true, DWRITE_FONT_WEIGHT_NORMAL);
    o.tiles.clear();
    if let Some(l) = styled {
        o.tiles = l
            .items
            .iter()
            .map(|b| {
                b.as_ref().map(|b| Rect {
                    x: (b.frame.x as f32 * s) as i32,
                    y: (b.frame.y as f32 * s) as i32,
                    w: (b.frame.w as f32 * s) as i32,
                    h: (b.frame.h as f32 * s) as i32,
                })
            })
            .collect();
    }
    // SAFETY: 所有 Direct2D 调用都在同一绘制目标的 BeginDraw 与 EndDraw 之间。
    unsafe {
        let brush = |c: D2D1_COLOR_F| t.CreateSolidColorBrush(&c, None);
        t.BeginDraw();
        let drawn = (|| -> windows::core::Result<()> {
            t.Clear(Some(&color(0.0, 0.0, 0.0, 0.0)));
            let panel = D2D1_ROUNDED_RECT {
                rect: rect_f(0.0, 0.0, width, height),
                radiusX: 28.0 * s,
                radiusY: 28.0 * s,
            };
            let stops = [
                D2D1_GRADIENT_STOP {
                    position: 0.0,
                    color: d2d(th.panel_top),
                },
                D2D1_GRADIENT_STOP {
                    position: 1.0,
                    color: d2d(th.panel_bottom),
                },
            ];
            let stops =
                t.CreateGradientStopCollection(&stops, D2D1_GAMMA_2_2, D2D1_EXTEND_MODE_CLAMP)?;
            let fill = t.CreateLinearGradientBrush(
                &D2D1_LINEAR_GRADIENT_BRUSH_PROPERTIES {
                    startPoint: Vector2 { X: 0.0, Y: 0.0 },
                    endPoint: Vector2 { X: 0.0, Y: height },
                },
                None,
                &stops,
            )?;
            t.FillRoundedRectangle(&panel, &fill);
            // 外轮廓 1 物理像素，描在面板内侧半像素处，不随缩放变粗。
            let edge = D2D1_ROUNDED_RECT {
                rect: rect_f(0.5, 0.5, width - 1.0, height - 1.0),
                radiusX: 28.0 * s - 0.5,
                radiusY: 28.0 * s - 0.5,
            };
            t.DrawRoundedRectangle(&edge, &brush(d2d(th.outline))?, 1.0, None);
            match styled {
                Some(l) if model.style == Style::Thumbnails => {
                    return draw_thumbs(t, &o.dwrite, model, l, icons, palette, &live);
                }
                Some(l) if model.tabs.is_some() => {
                    return draw_tabs(t, &o.dwrite, model, l, icons, palette);
                }
                Some(l) => return draw_list(t, &o.dwrite, model, l, icons, palette),
                None => {}
            }
            draw_title(t, &o.dwrite, &model.title, width, palette)?;
            let (fg_b, ring_b) = (brush(fg)?, brush(ring)?);
            let x0 = ((width - tiles_w) / 2.0).floor();
            for (i, tl) in model.tiles.iter().enumerate() {
                let (col, row) = (i % cols, i / cols);
                if row < first_row || row >= first_row + rows {
                    o.tiles.push(None);
                    continue;
                }
                let (x, y) = (
                    x0 + col as f32 * (tile + gap),
                    icons_row_y(row - first_row) as f32 * s,
                );
                // 命中范围含下方的名字位：点应用名与点图标等效。
                o.tiles.push(Some(Rect {
                    x: x as i32,
                    y: y as i32,
                    w: tile as i32,
                    h: ((TILE + NAME_H) as f32 * s) as i32,
                }));
                let alpha = if tl.dimmed { 0.5 } else { 1.0 };
                if i == model.selected {
                    // 选中环贴着图标，不乘淡显透明度。
                    let inset = RING_INSET as f32 * s;
                    let selection = D2D1_ROUNDED_RECT {
                        rect: rect_f(x + inset, y + inset, tile - 2.0 * inset, tile - 2.0 * inset),
                        radiusX: RING_RADIUS as f32 * s,
                        radiusY: RING_RADIUS as f32 * s,
                    };
                    t.FillRoundedRectangle(&selection, &brush(ring_fill)?);
                    t.DrawRoundedRectangle(&selection, &ring_b, RING_WIDTH as f32 * s, None);
                    // 应用名只跟着选中项：在该格正下方的名字位里居中，最宽一格，超出末尾省略。
                    if let Some(f) = &name_fmt {
                        let r = rect_f(x, y + tile, tile, NAME_H as f32 * s);
                        draw_text(t, &tl.app_name, f, r, &fg_b);
                    }
                }
                let inset = ICON_INSET as f32 * s;
                let inner = rect_f(x + inset, y + inset, tile - 2.0 * inset, tile - 2.0 * inset);
                draw_icon(
                    t,
                    icons.get(i).and_then(|b| b.as_deref()),
                    &tl.app_name,
                    inner,
                    20.0 * s,
                    (initial_fmt.as_ref(), fg),
                    alpha,
                )?;
                // 状态在格内右下角、窗口数在右上角，与格子边各隔 ICON_BADGE_INSET，落在选中描边的圆角以内；
                // 状态最宽 ICON_BADGE_MAX_W，超出时文字尾部省略。
                let (edge, bh) = (ICON_BADGE_INSET as f32 * s, BADGE_H as f32 * s);
                if let (Some(badge), Some(f)) = (tl.badge, &badge_fmt) {
                    let w =
                        badge_width(&o.dwrite, badge, f, s, false).min(ICON_BADGE_MAX_W as f32 * s);
                    let r = rect_f(x + tile - w - edge, y + tile - edge - bh, w, bh);
                    note_badge(i, &r, true);
                    draw_badge(t, badge, r, palette, f, alpha)?;
                }
                if let (true, Some(f)) = (tl.windows >= 2, &badge_fmt) {
                    let n = tl.windows.to_string();
                    let w = badge_width(&o.dwrite, &n, f, s, true);
                    let r = rect_f(x + tile - w - edge, y + edge, w, bh);
                    note_badge(i, &r, false);
                    draw_badge(t, &n, r, palette, f, alpha)?;
                }
            }
            let footer_y = icons_row_y(rows - 1) + TILE + NAME_H + FOOTER_GAP;
            draw_footer(
                t,
                &o.dwrite,
                model,
                has_footer.then_some(footer_y as f32 * s),
                width,
                palette,
            )
        })();
        // 中途出错也要结束本次绘制，保持 BeginDraw/EndDraw 配对。
        let ended = t.EndDraw(None, None);
        drawn.and(ended)?;
        let screen_dc = GetDC(None);
        let blend = BLENDFUNCTION {
            BlendOp: AC_SRC_OVER as u8,
            BlendFlags: 0,
            SourceConstantAlpha: 255,
            AlphaFormat: AC_SRC_ALPHA as u8,
        };
        let updated = UpdateLayeredWindow(
            o.hwnd,
            Some(screen_dc),
            Some(&POINT {
                x: frame.x,
                y: frame.y,
            }),
            Some(&SIZE {
                cx: size.0,
                cy: size.1,
            }),
            Some(sf.dc),
            Some(&POINT { x: 0, y: 0 }),
            COLORREF(0),
            Some(&blend),
            ULW_ALPHA,
        );
        ReleaseDC(None, screen_dc);
        updated?;
        SetWindowPos(
            o.hwnd,
            Some(HWND_TOPMOST),
            0,
            0,
            0,
            0,
            SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_SHOWWINDOW,
        )?;
    }

    o.frame = Some(frame);
    if model.tabs.is_some() {
        o.hover = None;
        let mut p = POINT::default();
        // SAFETY: 输出参数为有效的 POINT。
        o.still_at = unsafe { GetCursorPos(&mut p) }
            .is_ok()
            .then_some((p.x, p.y));
    }
    if o.cursor_at_show.is_none() {
        let mut p = POINT::default();
        // SAFETY: 输出参数为有效的 POINT。
        if unsafe { GetCursorPos(&mut p) }.is_ok() {
            o.cursor_at_show = Some((p.x, p.y));
        }
    }
    hookrt::watch_clicks(Some(frame), styled.is_some());
    // 浮层成功显示后才写本批报告（绘制失败时不算这一帧）。
    if model.style == Style::Thumbnails && styled.is_some() {
        report_batch(&want, &live);
    }
    Ok(())
}

/// 预热：事件循环启动时建好浮层窗口与工厂，并在不显示的情况下画一次示例文字与位图（加载字体与 Direct2D 渲染路径），
/// 使常驻程序启动后的第一次打开也满足首帧耗时。必须在主线程调用。
pub(crate) fn prewarm() {
    OVERLAY.with_borrow_mut(|slot| {
        if slot.is_none() {
            *slot = create();
        }
        let Some(o) = slot.as_ref() else { return };
        let Some(sf) = create_surface(&o.d2d, (64, 64)) else {
            return;
        };
        let t = &sf.target;
        let format = text_format(&o.dwrite, 13.0, false, DWRITE_FONT_WEIGHT_NORMAL);
        let px = [0x80u8; 16 * 16 * 4];
        let props = D2D1_BITMAP_PROPERTIES {
            pixelFormat: D2D1_PIXEL_FORMAT {
                format: DXGI_FORMAT_B8G8R8A8_UNORM,
                alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
            },
            dpiX: 96.0,
            dpiY: 96.0,
        };
        // SAFETY: Direct2D 调用都在同一绘制目标的 BeginDraw 与 EndDraw 之间。
        unsafe {
            t.BeginDraw();
            t.Clear(Some(&color(0.0, 0.0, 0.0, 0.0)));
            if let (Some(f), Ok(b)) = (
                &format,
                t.CreateSolidColorBrush(&color(1.0, 1.0, 1.0, 1.0), None),
            ) {
                draw_text(t, "预热 Aa 😀", f, rect_f(0.0, 0.0, 64.0, 32.0), &b);
            }
            if let Ok(bm) = t.CreateBitmap(
                D2D_SIZE_U {
                    width: 16,
                    height: 16,
                },
                Some(px.as_ptr().cast()),
                64,
                &props,
            ) {
                t.DrawBitmap(
                    &bm,
                    Some(&rect_f(0.0, 32.0, 32.0, 32.0)),
                    1.0,
                    D2D1_BITMAP_INTERPOLATION_MODE_LINEAR,
                    None,
                );
            }
            let _ = t.EndDraw(None, None);
        }
    });
}

/// 消息循环结束后在主线程先注销 DWM 缩略图，再释放绘图对象，避免延迟到进程卸载时析构。
pub(crate) fn shutdown() {
    if let Some(mut overlay) = OVERLAY.with_borrow_mut(Option::take) {
        overlay.thumbs.clear();
    }
}

/// 隐藏浮层，释放绘制表面并停止面板外点击的监听。必须在主线程调用。
pub(crate) fn hide() {
    OVERLAY.with_borrow_mut(|slot| {
        let Some(o) = slot.as_mut() else { return };
        hookrt::watch_clicks(None, false);
        // SAFETY: 隐藏本线程创建的窗口。
        let _ = unsafe { ShowWindow(o.hwnd, SW_HIDE) };
        o.surface = None;
        o.frame = None;
        o.tiles.clear();
        o.hover = None;
        o.moved = false;
        o.cursor_at_show = None;
        o.still_at = None;
        o.thumbs.clear();
        o.preview_frames.clear();
        o.kinds.clear();
    });
    BADGES.with_borrow_mut(Vec::clear);
    PARTS.with_borrow_mut(Vec::clear);
}

/// 面板内的鼠标事件：第一次移动发 `Moved`，所在图标格变化时发 `Hover`，左键按下时发 `Click`。`(x, y)` 为窗口内坐标。
fn on_mouse(x: i32, y: i32, down: bool) {
    let mut out = Vec::new();
    OVERLAY.with_borrow_mut(|o| {
        let Some(o) = o.as_mut() else { return };
        let at = o.frame.map(|f| (f.x + x, f.y + y));
        if !down && !o.moved && at.is_some() && at == o.cursor_at_show {
            return;
        }
        if !down {
            if at.is_some() && at == o.still_at {
                return;
            }
            o.still_at = None;
        }
        let hit = o.tiles.iter().position(|r| {
            r.is_some_and(|r| x >= r.x && x < r.x + r.w && y >= r.y && y < r.y + r.h)
        });
        if !o.moved {
            o.moved = true;
            out.push(OverlayMouse::Moved);
        }
        if down {
            out.extend(hit.map(OverlayMouse::Click));
        } else if let Some(i) = hit.filter(|i| Some(*i) != o.hover) {
            out.push(OverlayMouse::Hover(i));
        }
        o.hover = hit;
    });
    for m in out {
        event_loop::dispatch(Event::Overlay(m));
    }
}

unsafe extern "system" fn overlay_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        WM_MOUSEACTIVATE => return LRESULT(MA_NOACTIVATE as isize),
        WM_MOUSEMOVE | WM_LBUTTONDOWN if event_loop::busy() => {
            // SAFETY: 处理事件期间收到鼠标消息：重新投递，回到主循环再处理（见 event_loop::busy）。
            let _ = unsafe { PostMessageW(Some(hwnd), msg, wparam, lparam) };
        }
        WM_MOUSEMOVE | WM_LBUTTONDOWN => {
            let (x, y) = (
                (lparam.0 & 0xFFFF) as i16 as i32,
                ((lparam.0 >> 16) & 0xFFFF) as i16 as i32,
            );
            on_mouse(x, y, msg == WM_LBUTTONDOWN);
        }
        // SAFETY: 其余消息交给默认处理。
        _ => return unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
    LRESULT(0)
}

/// 测试与诊断用：浮层面板在屏幕上的位置（物理像素）；未显示时为 None。必须在主线程调用。
pub fn overlay_frame() -> Option<Rect> {
    OVERLAY.with_borrow(|o| o.as_ref().and_then(|o| o.frame))
}

/// 测试与诊断用：最近一帧画出的部件名，如 `heading`、`position`、`section:{行}`、`tab:{项}`、`check:{项}`、
/// `number:{项}`、`count:{行}`、`thumb`、`arrows`、`prompt`、`hint`；浮层未显示时为空。必须在主线程调用。
pub fn overlay_parts() -> Vec<String> {
    PARTS.with_borrow(Clone::clone)
}

/// 测试与诊断用：浮层第 `i` 项在屏幕上的位置（物理像素）；浮层未显示或该项不在可视区时为 None。必须在主线程调用。
pub fn overlay_tile_frame(i: usize) -> Option<Rect> {
    OVERLAY.with_borrow(|o| {
        let o = o.as_ref()?;
        let f = o.frame?;
        let r = o.tiles.get(i)?.as_ref()?;
        Some(Rect {
            x: f.x + r.x,
            y: f.y + r.y,
            ..*r
        })
    })
}

/// 测试与诊断用：浮层第 `i` 项当前画出的角标底板在屏幕上的位置（物理像素），先状态后窗口数；
/// 浮层未显示、该项不可见或没有角标时为空。必须在主线程调用。
pub fn overlay_badge_frames(i: usize) -> Vec<Rect> {
    let Some(f) = OVERLAY.with_borrow(|o| o.as_ref().and_then(|o| o.frame)) else {
        return Vec::new();
    };
    BADGES.with_borrow(|all| {
        all.get(i).map_or_else(Vec::new, |frames| {
            frames
                .iter()
                .map(|r| Rect {
                    x: f.x + r.x,
                    y: f.y + r.y,
                    ..*r
                })
                .collect()
        })
    })
}

/// 诊断：第 `i` 项可见且为新样式时当前显示的预览类型；标题列表样式恒为 `Icon`，应用图标样式为 None。必须在主线程调用。
pub fn overlay_preview_kind(i: usize) -> Option<PreviewKind> {
    OVERLAY.with_borrow(|o| o.as_ref()?.kinds.get(i).copied().flatten())
}

/// 诊断：缩略图样式下第 `i` 项预览框在屏幕上的位置（物理像素）；不可见或非缩略图样式时为 None。必须在主线程调用。
pub fn overlay_preview_frame(i: usize) -> Option<Rect> {
    OVERLAY.with_borrow(|o| {
        let o = o.as_ref()?;
        let f = o.frame?;
        let r = o.preview_frames.get(i)?.as_ref()?;
        Some(Rect {
            x: f.x + r.x,
            y: f.y + r.y,
            ..*r
        })
    })
}

/// 诊断：当前已注册的 DWM 缩略图数。必须在主线程调用。
pub(crate) fn thumb_count() -> u64 {
    OVERLAY.with_borrow(|o| o.as_ref().map_or(0, |o| o.thumbs.registered() as u64))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 预热创建的浮层应在退出时释放，同一线程再次预热时仍能重建。
    #[test]
    fn shutdown_releases_overlay_and_allows_prewarm_again() {
        for _ in 0..2 {
            prewarm();
            assert!(OVERLAY.with_borrow(Option::is_some));
            shutdown();
            assert!(OVERLAY.with_borrow(Option::is_none));
        }
    }

    #[test]
    fn text_width_ignores_center_alignment() {
        // 状态角标用居中格式：量出的宽度要与左对齐格式一致，不能因居中而变成 0。
        // SAFETY: 创建共享的 DirectWrite 工厂，参数为有效枚举。
        let dwrite: IDWriteFactory =
            unsafe { DWriteCreateFactory::<IDWriteFactory>(DWRITE_FACTORY_TYPE_SHARED) }
                .expect("DirectWrite 工厂");
        let left = text_format(&dwrite, 11.0, false, DWRITE_FONT_WEIGHT_NORMAL).expect("格式");
        let center = text_format(&dwrite, 11.0, true, DWRITE_FONT_WEIGHT_NORMAL).expect("格式");
        let (l, c) = (
            text_width(&dwrite, "Minimized", &left),
            text_width(&dwrite, "Minimized", &center),
        );
        assert!(l > 30.0 && (l - c).abs() < 0.5, "left={l} center={c}");
    }

    #[test]
    fn sys_colors_to_theme() {
        let t = theme_from_sys(
            0x00FF_FFFF,
            0x0000_0000,
            0x00D7_7800,
            overlay_theme(false).badge,
        );
        assert_eq!(t.badge, overlay_theme(false).badge);
        let white = Rgba {
            r: 1.0,
            g: 1.0,
            b: 1.0,
            a: 1.0,
        };
        let black = Rgba {
            r: 0.0,
            g: 0.0,
            b: 0.0,
            a: 1.0,
        };
        assert_eq!((t.panel_top, t.panel_bottom), (white, white));
        assert_eq!((t.fg, t.fg2, t.outline), (black, black, black));
        assert_eq!(
            t.ring,
            Rgba {
                r: 0.0,
                g: 120.0 / 255.0,
                b: 215.0 / 255.0,
                a: 1.0
            }
        );
        assert_eq!(t.ring_fill.a, 0.0);
    }
}
