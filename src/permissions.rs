//! Permission risk classification used by `apkstart diff`.
//!
//! * **Dangerous**: runtime permissions (protectionLevel `dangerous`); the
//!   user must grant them. ApkStart installs with `adb install -g`, which
//!   **grants all of them silently**, so a new one in an update is worth seeing.
//! * **Special**: app-op / settings-screen permissions that give broad power
//!   (overlay, accessibility, install other APKs, all-files access, ...).
//! * **Normal**: everything else, including app-defined custom permissions.

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Risk {
    Normal,
    Special,
    Dangerous,
}

impl Risk {
    pub fn as_str(self) -> &'static str {
        match self {
            Risk::Normal => "normal",
            Risk::Special => "special",
            Risk::Dangerous => "dangerous",
        }
    }
}

const DANGEROUS: &[(&str, &str)] = &[
    ("READ_CALENDAR", "calendar"),
    ("WRITE_CALENDAR", "calendar"),
    ("CAMERA", "camera"),
    ("READ_CONTACTS", "contacts"),
    ("WRITE_CONTACTS", "contacts"),
    ("GET_ACCOUNTS", "contacts"),
    ("ACCESS_FINE_LOCATION", "location"),
    ("ACCESS_COARSE_LOCATION", "location"),
    ("ACCESS_BACKGROUND_LOCATION", "location"),
    ("ACCESS_MEDIA_LOCATION", "location"),
    ("RECORD_AUDIO", "microphone"),
    ("READ_PHONE_STATE", "phone"),
    ("READ_PHONE_NUMBERS", "phone"),
    ("CALL_PHONE", "phone"),
    ("ANSWER_PHONE_CALLS", "phone"),
    ("READ_CALL_LOG", "call log"),
    ("WRITE_CALL_LOG", "call log"),
    ("PROCESS_OUTGOING_CALLS", "call log"),
    ("ADD_VOICEMAIL", "phone"),
    ("USE_SIP", "phone"),
    ("ACCEPT_HANDOVER", "phone"),
    ("BODY_SENSORS", "sensors"),
    ("BODY_SENSORS_BACKGROUND", "sensors"),
    ("ACTIVITY_RECOGNITION", "activity"),
    ("SEND_SMS", "sms"),
    ("RECEIVE_SMS", "sms"),
    ("READ_SMS", "sms"),
    ("RECEIVE_WAP_PUSH", "sms"),
    ("RECEIVE_MMS", "sms"),
    ("READ_EXTERNAL_STORAGE", "storage"),
    ("WRITE_EXTERNAL_STORAGE", "storage"),
    ("READ_MEDIA_IMAGES", "media"),
    ("READ_MEDIA_VIDEO", "media"),
    ("READ_MEDIA_AUDIO", "media"),
    ("READ_MEDIA_VISUAL_USER_SELECTED", "media"),
    ("BLUETOOTH_SCAN", "nearby devices"),
    ("BLUETOOTH_CONNECT", "nearby devices"),
    ("BLUETOOTH_ADVERTISE", "nearby devices"),
    ("NEARBY_WIFI_DEVICES", "nearby devices"),
    ("UWB_RANGING", "nearby devices"),
    ("POST_NOTIFICATIONS", "notifications"),
];

const SPECIAL: &[(&str, &str)] = &[
    ("SYSTEM_ALERT_WINDOW", "draw over other apps"),
    ("REQUEST_INSTALL_PACKAGES", "install other apps"),
    ("REQUEST_DELETE_PACKAGES", "uninstall other apps"),
    ("MANAGE_EXTERNAL_STORAGE", "all-files access"),
    ("QUERY_ALL_PACKAGES", "see all installed apps"),
    ("WRITE_SETTINGS", "modify system settings"),
    ("PACKAGE_USAGE_STATS", "usage access"),
    ("BIND_ACCESSIBILITY_SERVICE", "accessibility service"),
    ("BIND_DEVICE_ADMIN", "device admin"),
    ("BIND_NOTIFICATION_LISTENER_SERVICE", "read all notifications"),
    ("BIND_VPN_SERVICE", "VPN service"),
    ("BIND_INPUT_METHOD", "keyboard / input method"),
    ("SCHEDULE_EXACT_ALARM", "exact alarms"),
    ("USE_FULL_SCREEN_INTENT", "full-screen intents"),
    ("REQUEST_IGNORE_BATTERY_OPTIMIZATIONS", "ignore battery optimisation"),
    ("READ_PRIVILEGED_PHONE_STATE", "privileged phone state"),
    ("INSTALL_PACKAGES", "silent install (system)"),
    ("WRITE_SECURE_SETTINGS", "secure settings (system)"),
    ("READ_LOGS", "read system logs"),
    ("MANAGE_ACCOUNTS", "manage accounts"),
];

/// `(risk, group/description)` for a permission name.
pub fn classify(name: &str) -> (Risk, &'static str) {
    let Some(short) = name.strip_prefix("android.permission.") else {
        return (Risk::Normal, "custom");
    };
    if let Some((_, g)) = DANGEROUS.iter().find(|(p, _)| *p == short) {
        return (Risk::Dangerous, g);
    }
    if let Some((_, g)) = SPECIAL.iter().find(|(p, _)| *p == short) {
        return (Risk::Special, g);
    }
    (Risk::Normal, "normal")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classification() {
        assert_eq!(classify("android.permission.CAMERA"), (Risk::Dangerous, "camera"));
        assert_eq!(classify("android.permission.SYSTEM_ALERT_WINDOW").0, Risk::Special);
        assert_eq!(classify("android.permission.INTERNET").0, Risk::Normal);
        assert_eq!(classify("com.example.permission.C2D").1, "custom");
        assert!(Risk::Dangerous > Risk::Special && Risk::Special > Risk::Normal);
    }
}
