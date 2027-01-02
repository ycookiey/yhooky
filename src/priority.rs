//! The priority this process runs at.

/// Brings this process up to the normal priority when it was started at a
/// lower one; the processes it starts then run at the normal one too.
///
/// Claude Code waits for the answer of a hook, and git for that of
/// `commit-check`. A session kept at a low priority hands that down to what
/// it starts, and on a busy machine every start of a process (the checks
/// start git) then waits behind all other work. The start of this process,
/// before it gets here, still waits. The CPUs it may run on stay as they were.
#[cfg(windows)]
pub fn raise_to_normal() {
    use std::ffi::c_void;

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetCurrentProcess() -> *mut c_void;
        fn GetPriorityClass(process: *mut c_void) -> u32;
        fn SetPriorityClass(process: *mut c_void, class: u32) -> i32;
    }
    const NORMAL: u32 = 0x20;
    const IDLE: u32 = 0x40;
    const BELOW_NORMAL: u32 = 0x4000;

    // SAFETY: plain calls on this process's own handle.
    unsafe {
        let own = GetCurrentProcess();
        if matches!(GetPriorityClass(own), IDLE | BELOW_NORMAL) {
            SetPriorityClass(own, NORMAL);
        }
    }
}

/// Elsewhere a process usually may not raise its own priority.
#[cfg(not(windows))]
pub fn raise_to_normal() {}
