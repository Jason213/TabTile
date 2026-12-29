//! Windows 屏幕编号角标：设置窗口停在“显示器”页时，在每块屏可用区域的左上角显示大号编号。
//!
//! 每块屏一个分层弹出窗口（置顶、不激活、鼠标穿透、不进任务栏），内容用 Direct2D 画到 DIB 后 `UpdateLayeredWindow`：
//! 深色圆角底上的白色粗体数字。尺寸按该屏的缩放倍率换算物理像素。窗口建好后保留复用，隐藏时只 `SW_HIDE`。

use std::cell::RefCell;

use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, POINT, RECT, SIZE, WPARAM};
use windows::Win32::Graphics::Direct2D::{
    D2D1_FACTORY_TYPE_SINGLE_THREADED, D2D1_ROUNDED_RECT, D2D1CreateFactory, ID2D1Factory,
};
use windows::Win32::Graphics::DirectWrite::{
    DWRITE_FACTORY_TYPE_SHARED, DWRITE_FONT_WEIGHT_BOLD, DWriteCreateFactory, IDWriteFactory,
};
use windows::Win32::Graphics::Gdi::{AC_SRC_ALPHA, AC_SRC_OVER, BLENDFUNCTION, GetDC, ReleaseDC};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, GetWindowRect, HWND_TOPMOST, IsWindowVisible, RegisterClassW,
    SW_HIDE, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SWP_SHOWWINDOW, SetWindowPos, ShowWindow,
    ULW_ALPHA, UpdateLayeredWindow, WNDCLASSW, WS_EX_LAYERED, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW,
    WS_EX_TOPMOST, WS_EX_TRANSPARENT, WS_POPUP,
};
use windows::core::w;

use super::overlay::{color, create_surface, draw_text, rect_f, text_format};
use crate::{Display, Rect};

/// 角标边长、距可用区域左上角的内缩、圆角半径与数字字号（逻辑像素，乘该屏倍率得物理像素）。
const SIZE_DIP: f32 = 96.0;
const INSET: f32 = 24.0;
const RADIUS: f32 = 20.0;
const FONT: f32 = 60.0;

/// 工厂与已创建的角标窗口（主线程）；多于当前显示器数的隐藏备用。
struct Numbers {
    d2d: ID2D1Factory,
    dwrite: IDWriteFactory,
    windows: Vec<HWND>,
}

thread_local! {
    static NUMBERS: RefCell<Option<Numbers>> = const { RefCell::new(None) };
}

/// 角标窗口只显示内容、不处理输入（`WS_EX_TRANSPARENT` 让鼠标落到下面的窗口）。
unsafe extern "system" fn numbers_proc(hwnd: HWND, msg: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    // SAFETY: 系统按窗口过程约定调用，原样交给默认处理。
    unsafe { DefWindowProcW(hwnd, msg, w, l) }
}

/// 显示或更新角标：`displays` 的第 i 块（可用区域为物理像素）显示 i + 1，尺寸乘该屏倍率。必须在主线程调用。
pub(crate) fn show(displays: &[Display]) {
    NUMBERS.with_borrow_mut(|slot| {
        if slot.is_none() {
            *slot = create_factories();
        }
        let Some(n) = slot else {
            return;
        };
        while n.windows.len() < displays.len() {
            let Some(hwnd) = create_window() else {
                return;
            };
            n.windows.push(hwnd);
        }
        for (i, hwnd) in n.windows.iter().enumerate() {
            match displays.get(i) {
                Some(d) => {
                    if draw(n, *hwnd, &d.work, i + 1, d.scale as f32).is_none() {
                        log::error!("numbers: 绘制第 {} 块的角标失败", i + 1);
                    }
                }
                // SAFETY: 隐藏本线程创建的角标窗口。
                None => unsafe {
                    let _ = ShowWindow(*hwnd, SW_HIDE);
                },
            }
        }
    });
}

/// 消息循环结束后在主线程释放角标绘图工厂，避免延迟到进程卸载时析构。
pub(crate) fn shutdown() {
    NUMBERS.with_borrow_mut(Option::take);
}

/// 隐藏全部角标。
pub(crate) fn hide() {
    NUMBERS.with_borrow(|slot| {
        for hwnd in slot.iter().flat_map(|n| &n.windows) {
            // SAFETY: 隐藏本线程创建的角标窗口。
            unsafe {
                let _ = ShowWindow(*hwnd, SW_HIDE);
            }
        }
    });
}

/// 建 Direct2D 与 DirectWrite 工厂；失败时记日志并返回 None。
fn create_factories() -> Option<Numbers> {
    // SAFETY: 工厂为进程内对象。
    let made = unsafe {
        D2D1CreateFactory::<ID2D1Factory>(D2D1_FACTORY_TYPE_SINGLE_THREADED, None).and_then(|d2d| {
            Ok((
                d2d,
                DWriteCreateFactory::<IDWriteFactory>(DWRITE_FACTORY_TYPE_SHARED)?,
            ))
        })
    };
    match made {
        Ok((d2d, dwrite)) => Some(Numbers {
            d2d,
            dwrite,
            windows: Vec::new(),
        }),
        Err(e) => {
            log::error!("numbers: 创建 Direct2D/DirectWrite 工厂失败：{e}");
            None
        }
    }
}

/// 建一个角标窗口。每次都注册窗口类：同名类已注册时注册失败，不影响建窗口。
fn create_window() -> Option<HWND> {
    // SAFETY: 注册窗口类并创建本线程的分层弹出窗口；重复注册同名类失败无害。
    unsafe {
        let module = GetModuleHandleW(None).ok()?;
        let class = w!("TabTileDisplayNumber");
        let wc = WNDCLASSW {
            lpfnWndProc: Some(numbers_proc),
            hInstance: module.into(),
            lpszClassName: class,
            ..Default::default()
        };
        RegisterClassW(&wc);
        CreateWindowExW(
            WS_EX_LAYERED | WS_EX_TRANSPARENT | WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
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
        .inspect_err(|e| log::error!("numbers: 创建角标窗口失败：{e}"))
        .ok()
    }
}

/// 画编号为 `number` 的角标，放到可用区域 `work`（物理像素）左上角，置顶显示但不激活；尺寸、内缩与字号乘 `scale`
/// （该屏 DPI ÷ 96）。绘制或更新窗口任一步失败时返回 `None`，窗口保持原状。
fn draw(n: &Numbers, hwnd: HWND, work: &Rect, number: usize, scale: f32) -> Option<()> {
    let side = (SIZE_DIP * scale).round() as i32;
    let sf = create_surface(&n.d2d, (side, side))?;
    let format = text_format(&n.dwrite, FONT * scale, true, DWRITE_FONT_WEIGHT_BOLD)?;
    let t = &sf.target;
    let full = rect_f(0.0, 0.0, side as f32, side as f32);
    // SAFETY: 在本表面的 BeginDraw/EndDraw 之间绘制；之后用表面的内存 DC 更新本线程创建的分层窗口。
    unsafe {
        t.BeginDraw();
        t.Clear(Some(&color(0.0, 0.0, 0.0, 0.0)));
        let drawn = (|| -> Option<()> {
            let plate = t
                .CreateSolidColorBrush(&color(0.1, 0.1, 0.12, 0.78), None)
                .ok()?;
            t.FillRoundedRectangle(
                &D2D1_ROUNDED_RECT {
                    rect: full,
                    radiusX: RADIUS * scale,
                    radiusY: RADIUS * scale,
                },
                &plate,
            );
            let white = t
                .CreateSolidColorBrush(&color(1.0, 1.0, 1.0, 1.0), None)
                .ok()?;
            draw_text(t, &number.to_string(), &format, full, &white);
            Some(())
        })();
        // 中途出错也要结束本次绘制，保持 BeginDraw/EndDraw 配对。
        let ended = t.EndDraw(None, None).ok();
        drawn.and(ended)?;
        let screen_dc = GetDC(None);
        let blend = BLENDFUNCTION {
            BlendOp: AC_SRC_OVER as u8,
            BlendFlags: 0,
            SourceConstantAlpha: 255,
            AlphaFormat: AC_SRC_ALPHA as u8,
        };
        let inset = (INSET * scale).round() as i32;
        let updated = UpdateLayeredWindow(
            hwnd,
            Some(screen_dc),
            Some(&POINT {
                x: work.x + inset,
                y: work.y + inset,
            }),
            Some(&SIZE { cx: side, cy: side }),
            Some(sf.dc),
            Some(&POINT { x: 0, y: 0 }),
            COLORREF(0),
            Some(&blend),
            ULW_ALPHA,
        );
        ReleaseDC(None, screen_dc);
        updated.ok()?;
        SetWindowPos(
            hwnd,
            Some(HWND_TOPMOST),
            0,
            0,
            0,
            0,
            SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_SHOWWINDOW,
        )
        .ok()
    }
}

/// 测试与诊断用：当前可见角标的实际位置（物理像素）。
pub fn display_number_frames() -> Vec<Rect> {
    NUMBERS.with_borrow(|slot| {
        slot.iter()
            .flat_map(|n| &n.windows)
            .filter_map(|hwnd| {
                let mut r = RECT::default();
                // SAFETY: 查询本线程创建的角标窗口的可见性与位置。
                let visible = unsafe { IsWindowVisible(*hwnd).as_bool() };
                (visible && unsafe { GetWindowRect(*hwnd, &mut r) }.is_ok()).then_some(Rect {
                    x: r.left,
                    y: r.top,
                    w: r.right - r.left,
                    h: r.bottom - r.top,
                })
            })
            .collect()
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 空显示器列表只初始化工厂，不弹出角标窗口；退出后再次使用应能重建工厂。
    #[test]
    fn shutdown_releases_number_factories_and_allows_recreation() {
        for _ in 0..2 {
            show(&[]);
            assert!(NUMBERS.with_borrow(Option::is_some));
            shutdown();
            assert!(NUMBERS.with_borrow(Option::is_none));
        }
    }
}
