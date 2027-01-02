//! A process started below the normal priority raises itself to it.
#![cfg(windows)]

use std::os::windows::process::CommandExt;
use std::process::Command;

use yhooky::priority::raise_to_normal;

const BELOW_NORMAL: u32 = 0x4000;
const CHILD: &str = "YHOOKY_TEST_PRIORITY_CHILD";

/// Runs this test again as a process below normal, which raises itself.
#[test]
fn a_process_below_normal_comes_up_to_normal() {
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetCurrentProcess() -> *mut std::ffi::c_void;
        fn GetPriorityClass(process: *mut std::ffi::c_void) -> u32;
    }
    // SAFETY: plain calls on this process's own handle.
    let class = || unsafe { GetPriorityClass(GetCurrentProcess()) };
    if std::env::var_os(CHILD).is_some() {
        assert_eq!(class(), BELOW_NORMAL);
        raise_to_normal();
        assert_eq!(class(), 0x20);
        return;
    }
    let ran = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "a_process_below_normal_comes_up_to_normal"])
        .env(CHILD, "1")
        .creation_flags(BELOW_NORMAL)
        .output()
        .unwrap();
    assert!(
        ran.status.success(),
        "{}",
        String::from_utf8_lossy(&ran.stdout)
    );
}
