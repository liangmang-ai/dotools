use super::{APP_ID, NotificationPermissionStatus as Permission, Submission};
use block2::RcBlock;
use objc2::runtime::Bool;
use objc2_foundation::{NSBundle, NSError, NSString};
use objc2_user_notifications::{
    UNAuthorizationOptions, UNAuthorizationStatus, UNMutableNotificationContent,
    UNNotificationRequest, UNNotificationSettings, UNUserNotificationCenter,
};
use std::{ptr::NonNull, sync::mpsc, time::Duration};

fn bundled() -> bool {
    NSBundle::mainBundle()
        .bundleIdentifier()
        .is_some_and(|id| id.to_string() == APP_ID)
}

pub(super) fn permission() -> Permission {
    // Calling currentNotificationCenter outside an application bundle can
    // raise an Objective-C exception. Never fall back to another app's ID.
    if !bundled() {
        return Permission::Unavailable;
    }
    let (tx, rx) = mpsc::channel();
    let callback = RcBlock::new(move |settings: NonNull<UNNotificationSettings>| {
        // SAFETY: the framework provides a live settings object during the callback.
        let status = unsafe { settings.as_ref() }.authorizationStatus();
        let _ = tx.send(match status {
            UNAuthorizationStatus::NotDetermined => Permission::NotDetermined,
            UNAuthorizationStatus::Denied => Permission::Denied,
            UNAuthorizationStatus::Authorized
            | UNAuthorizationStatus::Provisional
            | UNAuthorizationStatus::Ephemeral => Permission::Granted,
            _ => Permission::Unavailable,
        });
    });
    UNUserNotificationCenter::currentNotificationCenter()
        .getNotificationSettingsWithCompletionHandler(&callback);
    rx.recv_timeout(Duration::from_secs(2))
        .unwrap_or(Permission::Unavailable)
}

pub(super) fn submit(title: &str, body: &str, permission: Permission) -> Submission {
    if !bundled() || matches!(permission, Permission::Denied | Permission::Unavailable) {
        return Submission::Failed(
            "DoTools.app is unavailable or notifications are disabled".into(),
        );
    }
    let center = UNUserNotificationCenter::currentNotificationCenter();
    if permission == Permission::NotDetermined {
        let (tx, rx) = mpsc::channel();
        let callback = RcBlock::new(move |granted: Bool, error: *mut NSError| {
            let _ = tx.send(granted.as_bool() && error.is_null());
        });
        center.requestAuthorizationWithOptions_completionHandler(
            UNAuthorizationOptions::Alert | UNAuthorizationOptions::Sound,
            &callback,
        );
        if !matches!(rx.recv_timeout(Duration::from_secs(5)), Ok(true)) {
            return Submission::Failed("notification authorization not granted".into());
        }
    }
    let id = uuid::Uuid::new_v4().to_string();
    let content = UNMutableNotificationContent::new();
    content.setTitle(&NSString::from_str(title));
    content.setBody(&NSString::from_str(body));
    let request = UNNotificationRequest::requestWithIdentifier_content_trigger(
        &NSString::from_str(&id),
        &content,
        None,
    );
    let (tx, rx) = mpsc::channel();
    let callback = RcBlock::new(move |error: *mut NSError| {
        // SAFETY: a non-null error is valid until this callback returns.
        let error = unsafe { error.as_ref() }.map(|e| e.localizedDescription().to_string());
        let _ = tx.send(error);
    });
    center.addNotificationRequest_withCompletionHandler(&request, Some(&callback));
    match rx.recv_timeout(Duration::from_secs(4)) {
        Ok(None) => Submission::Accepted(Some(id)),
        Ok(Some(error)) => Submission::Failed(error),
        Err(_) => Submission::Unknown("notification submission acknowledgement missing".into()),
    }
}
