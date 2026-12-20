use std::{ffi::OsStr, process::Command};

/// Builds a subprocess whose stdio is controlled by the caller and which never opens a Windows console.
pub(crate) fn command(program: impl AsRef<OsStr>) -> Command {
    let mut command = Command::new(program);
    crate::platform::configure_background_command(&mut command);
    command
}

pub(crate) fn curl_command() -> Command {
    let mut curl = command("curl");
    if cfg!(test) {
        // curl only honors -q as its first argument. Keep user settings
        // unchanged for the installed application.
        curl.arg("-q");
    }
    curl
}

#[test]
fn test_curl_ignores_user_configuration_before_any_options() {
    let mut curl = curl_command();
    curl.arg("--version");
    assert_eq!(curl.get_args().next(), Some(OsStr::new("-q")));
}
