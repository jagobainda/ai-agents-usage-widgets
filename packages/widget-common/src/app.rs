use std::cell::Cell;
use std::ffi::c_void;
use std::io;
use std::marker::PhantomData;
use std::ptr::{self, null, null_mut};
use std::sync::Arc;
use std::sync::atomic::{AtomicPtr, Ordering};

use tray_icon::menu::{ContextMenu, Menu, MenuEvent, MenuItem, PredefinedMenuItem};
use tray_icon::{Icon, MouseButton, MouseButtonState, TrayIcon, TrayIconBuilder, TrayIconEvent};
use windows_sys::Win32::Foundation::{
    ERROR_CLASS_ALREADY_EXISTS, HWND, LPARAM, LRESULT, TRUE, WPARAM,
};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GWLP_USERDATA, GetMessageW,
    GetWindowLongPtrW, HMENU, HWND_MESSAGE, MSG, PostMessageW, PostQuitMessage, RegisterClassW,
    SetMenuDefaultItem, SetWindowLongPtrW, TranslateMessage, WM_APP, WNDCLASSW,
};

use crate::config::WidgetConfig;
use crate::icons::RgbaImage;
use crate::popup::{self, PopupSlot};
use crate::promote;
use crate::provider::UsageProvider;
use crate::state::AppState;
use crate::utils::encode_wide;

const WM_APP_STATE_CHANGED: u32 = WM_APP + 1;
const WM_APP_OPEN_POPUP: u32 = WM_APP + 2;
const WM_APP_REFRESH: u32 = WM_APP + 3;
const WM_APP_QUIT: u32 = WM_APP + 4;

struct UiContext {
    state: Arc<AppState>,
    slot: Arc<PopupSlot>,
    tray: TrayIcon,
    open_popup: Cell<bool>,
    in_popup: Cell<bool>,
    quitting: Cell<bool>,
}

impl UiContext {
    fn sync_tray(&self) {
        if let Some(icon) = to_tray_icon(self.state.tray_icon()) {
            let _ = self.tray.set_icon(Some(icon));
        }
        let _ = self.tray.set_tooltip(Some(self.state.tray_title()));
    }
}

fn to_tray_icon(image: RgbaImage) -> Option<Icon> {
    Icon::from_rgba(image.rgba, image.width, image.height).ok()
}

/// # Safety
/// Must be called only by Windows for a notification window whose `GWLP_USERDATA` is either `0`
/// or the exposed address of a live `UiContext` owned on the same thread with no mutable alias.
unsafe extern "system" fn notify_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    // SAFETY: Caller guarantees hwnd is a valid notification window handle on this thread.
    let raw = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) };
    let ptr = ptr::with_exposed_provenance::<UiContext>(raw.cast_unsigned());
    if !ptr.is_null() {
        // SAFETY: notify_wnd_proc's safety contract requires any non-null GWLP_USERDATA to be
        // the exposed address of a live UiContext on this thread with no mutable alias; in this
        // module only NotifyWindow::bind_user_data writes a non-null pointer, and run_widget
        // keeps the returned UserDataGuard alive without forgetting it until before UiContext drops.
        let ui = unsafe { &*ptr };
        match msg {
            WM_APP_STATE_CHANGED => {
                ui.sync_tray();
                return 0;
            }
            WM_APP_OPEN_POPUP => {
                if !ui.quitting.get() && !ui.in_popup.get() && !ui.slot.is_open() {
                    ui.open_popup.set(true);
                }
                return 0;
            }
            WM_APP_REFRESH => {
                ui.state.trigger_refresh();
                return 0;
            }
            WM_APP_QUIT => {
                ui.quitting.set(true);
                ui.open_popup.set(false);
                ui.state.stop();
                if ui.slot.is_open() {
                    ui.slot.close();
                } else if !ui.in_popup.get() {
                    // SAFETY: PostQuitMessage takes only an exit code and posts WM_QUIT to this thread.
                    unsafe { PostQuitMessage(0) };
                }
                return 0;
            }
            _ => {}
        }
    }
    // SAFETY: Forwards the exact window message parameters received by notify_wnd_proc to Windows.
    unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
}

#[derive(Clone)]
struct NotifySender(Arc<AtomicPtr<c_void>>);

impl NotifySender {
    fn post(&self, msg: u32) {
        let hwnd = self.0.load(Ordering::Acquire);
        if !hwnd.is_null() {
            // SAFETY: PostMessageW is thread-safe and validates the HWND in the kernel; NotifyWindow
            // clears this pointer before DestroyWindow, and in the TOCTOU window after load a stale
            // HWND only causes PostMessageW to fail or deliver a spurious WM_APP message without
            // affecting memory safety.
            let _ = unsafe { PostMessageW(hwnd, msg, 0, 0) };
        }
    }
}

struct NotifyWindow {
    hwnd: HWND,
    sender: NotifySender,
}

impl NotifyWindow {
    fn sender(&self) -> NotifySender {
        self.sender.clone()
    }

    fn clear_user_data(&self) {
        // SAFETY: self.hwnd is a live notification window owned on this thread,
        // and storing 0 detaches any UiContext pointer from GWLP_USERDATA.
        let _ = unsafe { SetWindowLongPtrW(self.hwnd, GWLP_USERDATA, 0) };
    }

    fn bind_user_data<'a>(&'a self, ui: &'a UiContext) -> UserDataGuard<'a> {
        let ptr = (&raw const *ui).expose_provenance().cast_signed();
        // SAFETY: self.hwnd is a live notification window owned on this thread, ui is shared-borrowed
        // for 'a with no &mut UiContext, UserDataGuard::drop resets GWLP_USERDATA to 0 on normal
        // drop or unwind (and run_widget, the sole caller, does not forget it), and NotifyWindow::drop
        // also resets it to 0 before DestroyWindow.
        let _ = unsafe { SetWindowLongPtrW(self.hwnd, GWLP_USERDATA, ptr) };
        UserDataGuard {
            window: self,
            _ui: PhantomData,
        }
    }
}

impl Drop for NotifyWindow {
    fn drop(&mut self) {
        TrayIconEvent::set_event_handler(None::<fn(TrayIconEvent)>);
        MenuEvent::set_event_handler(None);
        self.sender.0.store(null_mut(), Ordering::Release);
        self.clear_user_data();
        // SAFETY: self.hwnd was created by CreateWindowExW on this thread, is owned exclusively
        // by NotifyWindow, and GWLP_USERDATA was just reset to 0 above.
        let _ = unsafe { DestroyWindow(self.hwnd) };
    }
}

struct UserDataGuard<'a> {
    window: &'a NotifyWindow,
    _ui: PhantomData<&'a UiContext>,
}

impl Drop for UserDataGuard<'_> {
    fn drop(&mut self) {
        self.window.clear_user_data();
    }
}

fn create_notify_window() -> Option<NotifyWindow> {
    let class_name = encode_wide("UsageWidgetNotifyWindow");
    // SAFETY: Passing null requests the HMODULE of the current executable without transferring ownership.
    let hinstance = unsafe { GetModuleHandleW(null()) };
    if hinstance.is_null() {
        return None;
    }
    let wnd_class = WNDCLASSW {
        lpfnWndProc: Some(notify_wnd_proc),
        hInstance: hinstance,
        lpszClassName: class_name.as_ptr(),
        ..Default::default()
    };
    // SAFETY: wnd_class is fully initialized, class_name stays alive and NUL-terminated for the call,
    // and notify_wnd_proc satisfies the WNDPROC signature.
    let atom = unsafe { RegisterClassW(&wnd_class) };
    if atom == 0
        && io::Error::last_os_error().raw_os_error() != Some(ERROR_CLASS_ALREADY_EXISTS as i32)
    {
        return None;
    }
    // SAFETY: The class is registered, class_name stays alive and NUL-terminated for the call,
    // HWND_MESSAGE is a valid parent constant, and GWLP_USERDATA starts at 0 during WM_CREATE.
    let hwnd = unsafe {
        CreateWindowExW(
            0,
            class_name.as_ptr(),
            null(),
            0,
            0,
            0,
            0,
            0,
            HWND_MESSAGE,
            null_mut(),
            hinstance,
            null(),
        )
    };
    if hwnd.is_null() {
        return None;
    }
    Some(NotifyWindow {
        hwnd,
        sender: NotifySender(Arc::new(AtomicPtr::new(hwnd))),
    })
}

fn set_default_menu_item(menu: &Menu) {
    let hmenu = menu.hpopupmenu();
    if hmenu != 0 {
        // SAFETY: menu is live for the call and hmenu is its non-null Win32 HMENU;
        // failure only omits bold styling on item 0 so the BOOL return is ignored.
        let _ = unsafe { SetMenuDefaultItem(hmenu as HMENU, 0, TRUE as u32) };
    }
}

pub fn run_widget(provider: Box<dyn UsageProvider>, config: &'static WidgetConfig) -> i32 {
    let state = AppState::new(provider, config);
    let slot = Arc::new(PopupSlot::default());

    let view_details_item = MenuItem::new("View details…", true, None);
    let refresh_item = MenuItem::new("Refresh now", true, None);
    let separator = PredefinedMenuItem::separator();
    let quit_item = MenuItem::new("Quit", true, None);

    let view_details_id = view_details_item.id().clone();
    let refresh_id = refresh_item.id().clone();
    let quit_id = quit_item.id().clone();

    let menu = Menu::new();
    let _ = menu.append_items(&[&view_details_item, &refresh_item, &separator, &quit_item]);
    set_default_menu_item(&menu);

    let mut builder = TrayIconBuilder::new()
        .with_id(config.tray_name)
        .with_menu(Box::new(menu))
        .with_menu_on_left_click(false)
        .with_menu_on_right_click(true)
        .with_tooltip(state.tray_title());
    if let Some(icon) = to_tray_icon(state.tray_icon()) {
        builder = builder.with_icon(icon);
    }
    let Ok(tray) = builder.build() else {
        state.stop();
        return 1;
    };

    let Some(notify) = create_notify_window() else {
        state.stop();
        return 1;
    };
    promote::spawn_promotion(config.app_name);

    let ui = UiContext {
        state: Arc::clone(&state),
        slot: Arc::clone(&slot),
        tray,
        open_popup: Cell::new(false),
        in_popup: Cell::new(false),
        quitting: Cell::new(false),
    };
    let _user_data = notify.bind_user_data(&ui);

    let tray_sender = notify.sender();
    TrayIconEvent::set_event_handler(Some(move |event| {
        if let TrayIconEvent::Click {
            button: MouseButton::Left,
            button_state: MouseButtonState::Up,
            ..
        } = event
        {
            tray_sender.post(WM_APP_OPEN_POPUP);
        }
    }));

    let menu_sender = notify.sender();
    MenuEvent::set_event_handler(Some(Arc::new(move |event: MenuEvent| {
        let msg = if event.id == view_details_id {
            WM_APP_OPEN_POPUP
        } else if event.id == refresh_id {
            WM_APP_REFRESH
        } else if event.id == quit_id {
            WM_APP_QUIT
        } else {
            return;
        };
        menu_sender.post(msg);
    })));

    let slot_for_listener = Arc::clone(&slot);
    let state_sender = notify.sender();
    state.add_listener(move || {
        slot_for_listener.request_repaint();
        state_sender.post(WM_APP_STATE_CHANGED);
    });

    state.start();

    let mut msg = MSG::default();
    while !ui.quitting.get() {
        // SAFETY: msg is a valid writable MSG and null_mut() reads messages for the current thread.
        if unsafe { GetMessageW(&mut msg, null_mut(), 0, 0) } <= 0 {
            break;
        }
        // SAFETY: msg was populated by the preceding successful GetMessageW call.
        let _ = unsafe { TranslateMessage(&msg) };
        // SAFETY: msg was populated by GetMessageW and GWLP_USERDATA points to live ui on this thread.
        let _ = unsafe { DispatchMessageW(&msg) };

        if ui.quitting.get() {
            break;
        }
        if ui.open_popup.replace(false) && !ui.in_popup.get() && !ui.slot.is_open() {
            ui.in_popup.set(true);
            popup::run_popup(&ui.state, &ui.slot);
            ui.in_popup.set(false);
            ui.open_popup.set(false);
        }
    }

    state.stop();
    0
}
