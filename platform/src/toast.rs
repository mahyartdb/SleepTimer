//! Toast notifications via WinRT. Unpackaged-app path: set an AUMID with
//! SetCurrentProcessExplicitAppUserModelID, build toast XML through
//! XmlDocument, show with CreateToastNotifierWithId. The Abort button's
//! Activated event fires in-process (no COM server, no registry); if the
//! app is dead the toast is informational only — the grace window is the
//! real abort surface.

use windows::Foundation::TypedEventHandler;
use windows::UI::Notifications::{
    ToastDismissedEventArgs, ToastNotification, ToastNotificationManager,
};
use windows::core::{HSTRING, IInspectable};

pub const AUMID: &str = "SleepTimer3";

const TOAST_XML: &str = concat!(
    r#"<toast scenario="reminder"><visual><binding template="ToastGeneric">"#,
    r#"<text>{title}</text><text>{body}</text>"#,
    r#"</binding></visual><actions>"#,
    r#"<action content="Abort" arguments="abort"/>"#,
    r#"</actions></toast>"#
);

/// Set the AUMID once at startup. Idempotent; failures just mean toasts
/// won't be attributed nicely — everything else keeps working.
pub fn init() {
    use windows::Win32::UI::Shell::SetCurrentProcessExplicitAppUserModelID;
    unsafe {
        let _ = SetCurrentProcessExplicitAppUserModelID(&HSTRING::from(AUMID));
    }
}

/// What the user did with the toast (we only care about the Abort case).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ToastOutcome {
    Shown,
}

/// Show a toast with an Abort action. The `on_abort` callback runs on a
/// WinRT thread when the user clicks the button.
pub fn show_with_abort(
    title: &str,
    body: &str,
    on_abort: impl Fn() + Send + 'static,
) -> ToastOutcome {
    let xml = TOAST_XML
        .replace("{title}", &xml_escape(title))
        .replace("{body}", &xml_escape(body));

    let parsed = match windows::Data::Xml::Dom::XmlDocument::new() {
        Ok(doc) => doc,
        Err(_) => return ToastOutcome::Shown,
    };
    if parsed.LoadXml(&HSTRING::from(xml)).is_err() {
        return ToastOutcome::Shown;
    }

    let Ok(notification) = ToastNotification::CreateToastNotification(&parsed) else {
        return ToastOutcome::Shown;
    };

    // Abort button click: fire the callback. WinRT event handlers run on
    // arbitrary threads; the callback must be Send.
    let handler = TypedEventHandler::<ToastNotification, IInspectable>::new(move |_, _| {
        on_abort();
        Ok(())
    });
    let _ = notification.Activated(&handler);

    // Also listen for dismissal so dropped toasts don't linger in the
    // journal as pending actions.
    let dismissed =
        TypedEventHandler::<ToastNotification, ToastDismissedEventArgs>::new(|_, _| Ok(()));
    let _ = notification.Dismissed(&dismissed);

    if let Ok(notifier) = ToastNotificationManager::CreateToastNotifierWithId(&HSTRING::from(AUMID))
    {
        let _ = notifier.Show(&notification);
    }
    ToastOutcome::Shown
}

fn xml_escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&apos;")
}
