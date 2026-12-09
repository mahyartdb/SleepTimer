//! Migration + IPC command parsing tests.

use crate::ipc::Command;
use crate::migrate;

#[test]
fn v2_prefs_default_is_empty() {
    let v = migrate::V2Prefs::default();
    assert!(v.hours.is_none() && v.action.is_none());
}

#[test]
fn command_parse_covers_all_verbs() {
    assert_eq!(Command::parse("show"), Some(Command::Show));
    assert_eq!(Command::parse("ABORT"), Some(Command::Cancel));
    assert_eq!(Command::parse("pause"), Some(Command::PauseToggle));
    assert_eq!(Command::parse("quit"), Some(Command::Quit));
    assert_eq!(Command::parse("explode"), None);
    assert_eq!(Command::parse(""), None);
}
