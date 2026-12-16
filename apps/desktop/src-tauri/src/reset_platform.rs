use std::sync::mpsc;
use std::time::Duration;

use tauri::{Manager, WebviewWindow};

pub(super) fn confirm(window: &WebviewWindow) -> Result<bool, String> {
    let (send, receive) = mpsc::channel();
    let app = window.app_handle().clone();
    let window = window.clone();
    app.run_on_main_thread(move || {
        let _ = send.send(show_confirmation(&window));
    })
    .map_err(|error| format!("MCAO could not open the reset confirmation: {error}"))?;
    receive
        .recv()
        .map_err(|_| "The reset confirmation closed unexpectedly.")?
}

#[cfg(target_os = "macos")]
fn show_confirmation(_window: &WebviewWindow) -> Result<bool, String> {
    use objc2::MainThreadMarker;
    use objc2_app_kit::{NSAlert, NSAlertSecondButtonReturn, NSAlertStyle};
    use objc2_foundation::NSString;

    let mtm =
        MainThreadMarker::new().ok_or("MCAO could not open the native reset confirmation.")?;
    let alert = NSAlert::new(mtm);
    alert.setAlertStyle(NSAlertStyle::Warning);
    alert.setMessageText(&NSString::from_str(super::CONFIRM_TITLE));
    alert.setInformativeText(&NSString::from_str(super::CONFIRM_MESSAGE));
    alert.addButtonWithTitle(&NSString::from_str("Cancel"));
    alert.addButtonWithTitle(&NSString::from_str(super::RESET_LABEL));
    Ok(alert.runModal() == NSAlertSecondButtonReturn)
}

#[cfg(windows)]
fn show_confirmation(window: &WebviewWindow) -> Result<bool, String> {
    use std::mem::size_of;
    use std::ptr;
    use windows_sys::Win32::UI::Controls::{
        TaskDialogIndirect, TASKDIALOGCONFIG, TASKDIALOGCONFIG_0, TASKDIALOG_BUTTON,
        TDF_ALLOW_DIALOG_CANCELLATION, TD_WARNING_ICON,
    };
    use windows_sys::Win32::UI::WindowsAndMessaging::IDCANCEL;

    const RESET: i32 = 1001;
    let wide = |text: &str| text.encode_utf16().chain([0]).collect::<Vec<_>>();
    let title = wide(super::CONFIRM_TITLE);
    let message = wide(super::CONFIRM_MESSAGE);
    let cancel = wide("Cancel");
    let reset = wide(super::RESET_LABEL);
    let buttons = [
        TASKDIALOG_BUTTON {
            nButtonID: IDCANCEL,
            pszButtonText: cancel.as_ptr(),
        },
        TASKDIALOG_BUTTON {
            nButtonID: RESET,
            pszButtonText: reset.as_ptr(),
        },
    ];
    let hwnd = window.hwnd().map_err(|error| error.to_string())?;
    let config = TASKDIALOGCONFIG {
        cbSize: size_of::<TASKDIALOGCONFIG>() as u32,
        hwndParent: hwnd.0,
        dwFlags: TDF_ALLOW_DIALOG_CANCELLATION,
        pszWindowTitle: title.as_ptr(),
        pszContent: message.as_ptr(),
        Anonymous1: TASKDIALOGCONFIG_0 {
            pszMainIcon: TD_WARNING_ICON,
        },
        cButtons: buttons.len() as u32,
        pButtons: buttons.as_ptr(),
        nDefaultButton: IDCANCEL,
        ..Default::default()
    };
    let mut selected = IDCANCEL;
    // SAFETY: All pointers in the configuration outlive this synchronous call.
    let status =
        unsafe { TaskDialogIndirect(&config, &mut selected, ptr::null_mut(), ptr::null_mut()) };
    if status < 0 {
        return Err("MCAO could not open the native reset confirmation.".into());
    }
    Ok(selected == RESET)
}

#[cfg(not(any(target_os = "macos", windows)))]
fn show_confirmation(_window: &WebviewWindow) -> Result<bool, String> {
    Err("Factory reset is supported on macOS and Windows.".into())
}

type Completion = mpsc::Sender<Result<(), String>>;
type WebviewOperation = fn(tauri::webview::PlatformWebview, Completion) -> Result<(), String>;

#[cfg(any(target_os = "macos", windows))]
const CLOUD_WORK_SETTLED: &str =
    "window.localStorage.getItem('motif.cloud-work.pending-approval') === null";
#[cfg(any(target_os = "macos", windows))]
const CLOUD_WORK_BLOCKED: &str =
    "MCAO could not rule out an unconfirmed Cloud Work submission. Check Cloud Work before resetting.";

pub(super) fn ensure_cloud_work_settled(
    window: &WebviewWindow,
    timeout: Duration,
) -> Result<(), String> {
    operate(window, timeout, check_cloud_work)
}

pub(super) fn clear_browsing_data(window: &WebviewWindow, timeout: Duration) -> Result<(), String> {
    operate(window, timeout, clear)
}

fn operate(
    window: &WebviewWindow,
    timeout: Duration,
    operation: WebviewOperation,
) -> Result<(), String> {
    #[cfg(windows)]
    let app_data = window
        .app_handle()
        .path()
        .app_local_data_dir()
        .and_then(|path| path.canonicalize().map_err(Into::into))
        .map_err(|error| error.to_string())?;
    let (send, receive) = mpsc::channel();
    window
        .with_webview(move |webview| {
            #[cfg(windows)]
            if let Err(error) = check_webview_profile(&webview, &app_data) {
                let _ = send.send(Err(error));
                return;
            }
            if let Err(error) = operation(webview, send.clone()) {
                let _ = send.send(Err(error));
            }
        })
        .map_err(|error| error.to_string())?;
    receive
        .recv_timeout(timeout)
        .map_err(|_| "The WebView did not confirm that it was ready for reset.")?
}

#[cfg(target_os = "macos")]
fn check_cloud_work(
    webview: tauri::webview::PlatformWebview,
    complete: Completion,
) -> Result<(), String> {
    use block2::RcBlock;
    use objc2::runtime::AnyObject;
    use objc2_foundation::{NSError, NSNumber, NSString};
    use objc2_web_kit::WKWebView;

    let callback = RcBlock::new(move |value: *mut AnyObject, error: *mut NSError| {
        // SAFETY: WebKit owns both callback arguments for this call.
        let settled = error.is_null()
            && unsafe { value.as_ref() }
                .and_then(|value| value.downcast_ref::<NSNumber>())
                .is_some_and(NSNumber::boolValue);
        let _ = complete.send(
            settled
                .then_some(())
                .ok_or_else(|| CLOUD_WORK_BLOCKED.into()),
        );
    });
    // SAFETY: Tauri supplies the live WKWebView on its main thread; WebKit copies the block.
    unsafe {
        let view = &*webview.inner().cast::<WKWebView>();
        view.evaluateJavaScript_completionHandler(
            &NSString::from_str(CLOUD_WORK_SETTLED),
            Some(&callback),
        );
    }
    Ok(())
}

#[cfg(windows)]
fn check_webview_profile(
    webview: &tauri::webview::PlatformWebview,
    app_data: &std::path::Path,
) -> Result<(), String> {
    use webview2_com::Microsoft::Web::WebView2::Win32::ICoreWebView2_13;
    use windows_core::{Interface, PWSTR};

    let mut profile_path = PWSTR::null();
    // SAFETY: The controller is on its UI thread and writes an owned COM string.
    unsafe {
        webview
            .controller()
            .CoreWebView2()
            .and_then(|view| view.cast::<ICoreWebView2_13>())
            .and_then(|view| view.Profile())
            .and_then(|profile| profile.ProfilePath(&mut profile_path))
    }
    .map_err(|error| format!("MCAO could not identify its WebView profile: {error}"))?;
    let path = std::path::PathBuf::from(webview2_com::take_pwstr(profile_path));
    let owned = path
        .canonicalize()
        .is_ok_and(|path| path != app_data && path.starts_with(app_data));
    owned.then_some(()).ok_or_else(|| {
        "MCAO cannot reset a WebView profile outside its own application data folder.".into()
    })
}

#[cfg(windows)]
fn check_cloud_work(
    webview: tauri::webview::PlatformWebview,
    complete: Completion,
) -> Result<(), String> {
    use webview2_com::ExecuteScriptCompletedHandler;
    use windows_core::HSTRING;

    let callback = ExecuteScriptCompletedHandler::create(Box::new(move |result, value| {
        let _ = complete.send(
            (result.is_ok() && value == "true")
                .then_some(())
                .ok_or_else(|| CLOUD_WORK_BLOCKED.into()),
        );
        Ok(())
    }));
    // SAFETY: Tauri invokes this closure on the controller's UI thread.
    unsafe {
        webview
            .controller()
            .CoreWebView2()
            .and_then(|view| view.ExecuteScript(&HSTRING::from(CLOUD_WORK_SETTLED), &callback))
    }
    .map_err(|error| error.to_string())
}

#[cfg(not(any(target_os = "macos", windows)))]
fn check_cloud_work(
    _webview: tauri::webview::PlatformWebview,
    _complete: Completion,
) -> Result<(), String> {
    Err("Factory reset is supported on macOS and Windows.".into())
}

#[cfg(target_os = "macos")]
fn clear(webview: tauri::webview::PlatformWebview, complete: Completion) -> Result<(), String> {
    use block2::RcBlock;
    use objc2::MainThreadMarker;
    use objc2_foundation::NSDate;
    use objc2_web_kit::{WKWebView, WKWebsiteDataStore};

    let mtm = MainThreadMarker::new().ok_or("MCAO could not access the native WebView.")?;
    // SAFETY: Tauri exposes the live WKWebView pointer and runs this closure on its main thread.
    let view = unsafe { &*webview.inner().cast::<WKWebView>() };
    let handler = RcBlock::new(move || {
        let _ = complete.send(Ok(()));
    });
    // SAFETY: The view and data store are used on the main thread. WebKit copies the completion block.
    unsafe {
        let store = view.configuration().websiteDataStore();
        store.removeDataOfTypes_modifiedSince_completionHandler(
            &WKWebsiteDataStore::allWebsiteDataTypes(mtm),
            &NSDate::dateWithTimeIntervalSince1970(0.0),
            &handler,
        );
    }
    Ok(())
}

#[cfg(windows)]
fn clear(webview: tauri::webview::PlatformWebview, complete: Completion) -> Result<(), String> {
    use webview2_com::ClearBrowsingDataCompletedHandler;
    use webview2_com::Microsoft::Web::WebView2::Win32::{ICoreWebView2Profile2, ICoreWebView2_13};
    use windows_core::Interface;

    let handler = ClearBrowsingDataCompletedHandler::create(Box::new(move |result| {
        let _ = complete.send(result.map_err(|error| error.to_string()));
        Ok(())
    }));
    // SAFETY: Tauri invokes this callback on the WebView2 controller's UI thread.
    unsafe {
        webview
            .controller()
            .CoreWebView2()
            .and_then(|view| view.cast::<ICoreWebView2_13>())
            .and_then(|view| view.Profile())
            .and_then(|profile| profile.cast::<ICoreWebView2Profile2>())
            .and_then(|profile| profile.ClearBrowsingDataAll(&handler))
    }
    .map_err(|error| error.to_string())
}

#[cfg(not(any(target_os = "macos", windows)))]
fn clear(_webview: tauri::webview::PlatformWebview, _complete: Completion) -> Result<(), String> {
    Err("Factory reset is supported on macOS and Windows.".into())
}
