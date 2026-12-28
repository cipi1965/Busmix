use super::{Content, Size, work};
use std::cell::Cell;
use std::ffi::c_void;
use std::rc::Rc;
use std::sync::atomic::{AtomicIsize, Ordering::SeqCst};
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Gdi::{BLACK_BRUSH, GetStockObject, HBRUSH};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Ole::OleInitialize;
use windows::Win32::UI::HiDpi::*;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{HSTRING, PCWSTR, w};

const WAKE: u32 = WM_APP + 1;
/// Gets the queue's messages: unlike a thread's own, they also arrive while a plugin shows a question.
static QUEUE: AtomicIsize = AtomicIsize::new(0);

fn module() -> HINSTANCE {
    unsafe { GetModuleHandleW(None) }.unwrap_or_default().into()
}

pub fn prepare() {
    unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        let _ = OleInitialize(None);
        let class = |name: PCWSTR, procedure: WNDPROC| WNDCLASSW {
            lpfnWndProc: procedure,
            hInstance: module(),
            lpszClassName: name,
            hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
            hbrBackground: HBRUSH(GetStockObject(BLACK_BRUSH).0),
            ..Default::default()
        };
        RegisterClassW(&class(w!("BusmixQueue"), Some(on_queue)));
        RegisterClassW(&class(w!("BusmixPlugin"), Some(on_window)));
        let queue = CreateWindowExW(
            WINDOW_EX_STYLE(0),
            w!("BusmixQueue"),
            w!(""),
            WINDOW_STYLE(0),
            0,
            0,
            0,
            0,
            HWND_MESSAGE,
            None,
            module(),
            None,
        );
        QUEUE.store(queue.map_or(0, |q| q.0 as isize), SeqCst);
    }
}

pub fn run() {
    let mut message = MSG::default();
    unsafe {
        while GetMessageW(&mut message, None, 0, 0).0 > 0 {
            let _ = TranslateMessage(&message);
            DispatchMessageW(&message);
        }
    }
}

pub fn wake() {
    let queue = HWND(QUEUE.load(SeqCst) as *mut c_void);
    let _ = unsafe { PostMessageW(queue, WAKE, WPARAM(0), LPARAM(0)) };
}

unsafe extern "system" fn on_queue(window: HWND, message: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    if message == WAKE {
        work();
        return LRESULT(0);
    }
    unsafe { DefWindowProcW(window, message, w, l) }
}

struct Inside {
    key: u64,
    content: Rc<dyn Content>,
    /// It has a size of its own by now
    shown: Cell<bool>,
}

unsafe extern "system" fn on_window(window: HWND, message: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    unsafe {
        let inside = GetWindowLongPtrW(window, GWLP_USERDATA) as *const Inside;
        if let Some(inside) = inside.as_ref() {
            match message {
                WM_CLOSE => {
                    let _ = ShowWindow(window, SW_HIDE);
                    crate::host::closed(inside.key);
                    return LRESULT(0);
                }
                WM_ACTIVATE => crate::guard::window(inside.key),
                WM_SIZING => {
                    let rect = &mut *(l.0 as *mut RECT);
                    let edges = outside(window);
                    let size = Size {
                        width: (rect.right - rect.left) as f64 - edges.width,
                        height: (rect.bottom - rect.top) as f64 - edges.height,
                    };
                    let fit = inside.content.fit(size);
                    let (width, height) = ((fit.width + edges.width) as i32, (fit.height + edges.height) as i32);
                    // the edge that isn't dragged stays
                    if [WMSZ_LEFT, WMSZ_TOPLEFT, WMSZ_BOTTOMLEFT].contains(&(w.0 as u32)) {
                        rect.left = rect.right - width;
                    } else {
                        rect.right = rect.left + width;
                    }
                    if [WMSZ_TOP, WMSZ_TOPLEFT, WMSZ_TOPRIGHT].contains(&(w.0 as u32)) {
                        rect.top = rect.bottom - height;
                    } else {
                        rect.bottom = rect.top + height;
                    }
                    return LRESULT(1);
                }
                WM_SIZE if inside.shown.get() && w.0 as u32 != SIZE_MINIMIZED => {
                    let (width, height) = ((l.0 & 0xffff) as f64, (l.0 >> 16 & 0xffff) as f64);
                    inside.content.resized(Size { width, height });
                }
                _ => {}
            }
        }
        DefWindowProcW(window, message, w, l)
    }
}

/// What a window's frame adds
fn outside(window: HWND) -> Size {
    unsafe {
        let mut rect = RECT::default();
        let style = WINDOW_STYLE(GetWindowLongPtrW(window, GWL_STYLE) as u32);
        let _ = AdjustWindowRectExForDpi(&mut rect, style, false, WINDOW_EX_STYLE(0), GetDpiForWindow(window));
        Size { width: (rect.right - rect.left) as f64, height: (rect.bottom - rect.top) as f64 }
    }
}

pub struct Window {
    window: HWND,
    inside: Box<Inside>,
}

impl Window {
    /// Not shown yet
    pub fn new(key: u64, title: &str, size: Size, resizable: bool, content: Rc<dyn Content>) -> Self {
        let mut style = WS_OVERLAPPED | WS_CAPTION | WS_SYSMENU | WS_MINIMIZEBOX | WS_CLIPCHILDREN;
        if resizable {
            style |= WS_THICKFRAME | WS_MAXIMIZEBOX;
        }
        let inside = Box::new(Inside { key, content, shown: Cell::new(false) });
        let window = unsafe {
            let window = CreateWindowExW(
                WINDOW_EX_STYLE(0),
                w!("BusmixPlugin"),
                &HSTRING::from(title),
                style,
                CW_USEDEFAULT,
                CW_USEDEFAULT,
                100,
                100,
                None,
                None,
                module(),
                None,
            );
            let window = window.unwrap_or_default();
            SetWindowLongPtrW(window, GWLP_USERDATA, &*inside as *const Inside as isize);
            window
        };
        let this = Self { window, inside };
        this.resize(size);
        this
    }
    pub fn parent(&self) -> *mut c_void {
        self.window.0
    }
    pub fn scale(&self) -> f64 {
        unsafe { GetDpiForWindow(self.window) as f64 / 96.0 }
    }
    pub fn show(&self) {
        self.inside.shown.set(true);
        unsafe {
            let _ = ShowWindow(self.window, if IsIconic(self.window).as_bool() { SW_RESTORE } else { SW_SHOW });
            let _ = SetForegroundWindow(self.window);
        }
    }
    pub fn set_title(&self, title: &str) {
        let _ = unsafe { SetWindowTextW(self.window, &HSTRING::from(title)) };
    }
    pub fn resize(&self, size: Size) {
        let edges = outside(self.window);
        let (width, height) = ((size.width + edges.width) as i32, (size.height + edges.height) as i32);
        let flags = SWP_NOMOVE | SWP_NOZORDER | SWP_NOACTIVATE;
        let _ = unsafe { SetWindowPos(self.window, None, 0, 0, width, height, flags) };
    }
}

impl Drop for Window {
    fn drop(&mut self) {
        unsafe {
            SetWindowLongPtrW(self.window, GWLP_USERDATA, 0);
            let _ = DestroyWindow(self.window);
        }
    }
}
